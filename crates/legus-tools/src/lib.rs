use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Component, PathBuf};

/// Hasil eksekusi sebuah tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub success: bool,
    pub output: String,
}

/// Definisi tool yang tersedia.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Fungsi eksekusi tool.
type ToolFn = Box<dyn Fn(Value, bool) -> Result<ToolResult> + Send + Sync>;

/// Validasi path: hanya izinkan path relatif di dalam working directory.
/// Tolak absolute path dan path yang mengandung `..`.
fn validate_path(path: &str, allow_outside: bool) -> Result<PathBuf> {
    let p = PathBuf::from(path);
    if allow_outside {
        return Ok(p);
    }

    // Symlink bisa menunjuk ke luar folder walau path-nya relatif.
    let probe = if p.exists() {
        p.clone()
    } else {
        p.parent().map(|x| x.to_path_buf()).unwrap_or_default()
    };
    // Kedua sisi harus dikanonikalisasi: di Windows hasil canonicalize
    // memakai prefiks \\?\ yang tidak sama dengan current_dir() biasa.
    let target = std::fs::canonicalize(&probe).ok();
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|c| std::fs::canonicalize(c).ok());
    if let (Some(target), Some(cwd)) = (target, cwd) {
        if !target.starts_with(&cwd) {
            return Err(anyhow::anyhow!(
                "Path keluar folder kerja melalui symlink: {path}"
            ));
        }
    }

    // Tolak path absolut. `has_root()` juga menangkap path berakar tanpa
    // drive seperti "/etc/passwd" dan "\Windows\x" yang di Windows
    // dianggap relatif oleh is_absolute() tetapi tetap keluar dari
    // direktori kerja.
    if p.is_absolute() || p.has_root() {
        return Err(anyhow::anyhow!("Path absolut tidak diizinkan: {path}"));
    }

    // Folder cadangan milik tool sendiri: menulis ke sana merusak mekanisme undo.
    if p.components().any(|c| c.as_os_str() == ".legus") {
        return Err(anyhow::anyhow!(
            "Path di dalam .legus tidak boleh disentuh tool: {path}"
        ));
    }

    // Tolak komponen `..` (traversal di luar working directory)
    for component in p.components() {
        if matches!(component, Component::ParentDir) {
            return Err(anyhow::anyhow!("Path tidak boleh mengandung '..': {path}"));
        }
    }

    Ok(p)
}

/// Registry yang menyimpan dan mengeksekusi built-in tools.
pub struct ToolRegistry {
    tools: HashMap<String, ToolDef>,
    handlers: HashMap<String, ToolFn>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self {
            tools: HashMap::new(),
            handlers: HashMap::new(),
        }
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Daftarkan sebuah tool beserta handler-nya.
    pub fn register(&mut self, def: ToolDef, handler: ToolFn) {
        let name = def.name.clone();
        self.tools.insert(name.clone(), def);
        self.handlers.insert(name, handler);
    }

    /// Kembalikan semua definisi tools untuk dikirim ke LLM.
    pub fn list(&self) -> Vec<ToolDef> {
        self.tools.values().cloned().collect()
    }

    /// Eksekusi tool berdasarkan nama dan argumen JSON.
    /// Jalankan tool. `allow_outside` melepas batas folder untuk tool berkas.
    pub fn execute(
        &self,
        name: &str,
        arguments: Value,
        allow_outside: bool,
    ) -> Result<ToolResult> {
        let handler = self
            .handlers
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("Tool '{name}' tidak terdaftar"))?;
        handler(arguments, allow_outside)
    }
}

// Built-in tools MVP: read, write, edit, grep, ls, bash

fn read_file(args: Value, allow_outside: bool) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' diperlukan untuk tool read"))?;
    let p = validate_path(path, allow_outside)?;

    // Batas baca: berkas besar tidak boleh masuk memori dan konteks sekaligus.
    const MAX_BYTES: u64 = 1024 * 1024;
    let mut file = std::fs::File::open(&p)
        .with_context(|| format!("Gagal membuka {}", p.display()))?;
    let mut buf: Vec<u8> = Vec::new();
    use std::io::Read;
    file.by_ref()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("Gagal membaca {}", p.display()))?;
    let truncated = buf.len() as u64 > MAX_BYTES;
    buf.truncate(MAX_BYTES as usize);

    let mut content = String::from_utf8_lossy(&buf).to_string();
    if truncated {
        // Potong di batas baris agar potongan terakhir tidak setengah karakter.
        if let Some(cut) = content.rfind('\n') {
            content.truncate(cut + 1);
        }
        content.push_str("\n… (berkas lebih dari 1 MB; hanya bagian awal yang ditampilkan)\n");
    }

    Ok(ToolResult {
        success: true,
        output: content,
    })
}

/// Berkas catatan cadangan untuk undo.
const BACKUP_LOG: &str = ".legus/backups.jsonl";

/// Selisih ringkas antara isi lama dan baru: baris dihapus lalu baris ditambah,
/// hanya pada bagian tengah yang berbeda.
fn simple_diff(old: &str, new: &str, max_lines: usize) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();

    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len().saturating_sub(prefix)
        && suffix < b.len().saturating_sub(prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let removed = &a[prefix..a.len() - suffix];
    let added = &b[prefix..b.len() - suffix];

    let mut out: Vec<String> = Vec::new();
    for l in removed.iter().take(max_lines) {
        out.push(format!("- {l}"));
    }
    for l in added.iter().take(max_lines) {
        out.push(format!("+ {l}"));
    }
    let hidden = removed.len().saturating_sub(max_lines) + added.len().saturating_sub(max_lines);
    if hidden > 0 {
        out.push(format!("… {hidden} baris lain"));
    }
    out.join("\n")
}

/// Simpan isi berkas sebelum diubah agar bisa dibatalkan dengan `legus undo`.
fn record_backup(path: &std::path::Path, previous: Option<&str>) -> Result<()> {
    record_backup_at(path, previous, BACKUP_LOG)
}

/// Versi record_backup dengan jalur log eksplisit (dipakai pengujian).
fn record_backup_at(path: &std::path::Path, previous: Option<&str>, log: &str) -> Result<()> {
    if let Some(dir) = std::path::Path::new(log).parent() {
        std::fs::create_dir_all(dir)?;
    }
    let entry = serde_json::json!({
        "path": path.to_string_lossy(),
        "previous": previous,
    });
    let mut line = serde_json::to_string(&entry)?;
    line.push('\n');

    // Pangkas riwayat lama agar log cadangan tidak tumbuh tanpa batas.
    // Hanya dibaca ulang saat berkas sudah besar, supaya menulis tidak lambat.
    const MAX_BACKUP_BYTES: u64 = 2 * 1024 * 1024;
    const MAX_BACKUPS: usize = 200;
    let size = std::fs::metadata(log).map(|m| m.len()).unwrap_or(0);
    if size > MAX_BACKUP_BYTES {
        let existing = std::fs::read_to_string(log).unwrap_or_default();
        let kept: Vec<&str> = existing.lines().filter(|l| !l.trim().is_empty()).collect();
        let keep = kept.len().min(MAX_BACKUPS - 1);
        let mut trimmed = kept[kept.len() - keep..].join("\n");
        if !trimmed.is_empty() {
            trimmed.push('\n');
        }
        std::fs::write(log, trimmed)?;
    }

    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)?;
    f.write_all(line.as_bytes())?;
    Ok(())
}

/// Batalkan perubahan berkas terakhir. Mengembalikan deskripsi aksi.
pub fn undo_last() -> Result<String> {
    undo_last_at(BACKUP_LOG)
}

/// Versi undo_last dengan jalur log eksplisit (dipakai pengujian).
fn undo_last_at(log: &str) -> Result<String> {
    let content = std::fs::read_to_string(log)
        .map_err(|_| anyhow::anyhow!("Tidak ada perubahan untuk dibatalkan"))?;
    let mut lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
    let Some(last) = lines.pop() else {
        return Err(anyhow::anyhow!("Tidak ada perubahan untuk dibatalkan"));
    };
    let v: Value = serde_json::from_str(last)?;
    let path = v
        .get("path")
        .and_then(|p| p.as_str())
        .ok_or_else(|| anyhow::anyhow!("Catatan cadangan rusak"))?;
    // Log cadangan adalah berkas biasa; jangan percaya isinya untuk menulis
    // ke luar direktori kerja.
    let target = std::path::Path::new(path);
    if target.is_absolute()
        || target.has_root()
        || target.components().any(|c| c.as_os_str() == "..")
    {
        return Err(anyhow::anyhow!(
            "Catatan cadangan menunjuk path di luar folder kerja: {path}"
        ));
    }

    let previous = v.get("previous").and_then(|p| p.as_str());

    match previous {
        Some(old) => std::fs::write(path, old)?,
        None => {
            // Berkas baru dibuat; undo berarti menghapusnya.
            let _ = std::fs::remove_file(path);
        }
    }

    // Tulis ulang log tanpa entri terakhir.
    let mut rest = lines.join("\n");
    if !rest.is_empty() {
        rest.push('\n');
    }
    std::fs::write(log, rest)?;

    Ok(format!("Dibatalkan: {path}"))
}

fn write_file(args: Value, allow_outside: bool) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' diperlukan untuk tool write"))?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'content' diperlukan untuk tool write"))?;
    let p = validate_path(path, allow_outside)?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Gagal membuat direktori {}", parent.display()))?;
    }

    let previous = match std::fs::read_to_string(&p) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(anyhow::anyhow!(
                "{} ada tetapi tidak bisa dibaca ({e}); penulisan dibatalkan agar isinya tidak rusak",
                p.display()
            ))
        }
    };
    record_backup(&p, previous.as_deref())?;
    std::fs::write(&p, content).with_context(|| format!("Gagal menulis {}", p.display()))?;

    let diff = simple_diff(previous.as_deref().unwrap_or(""), content, 40);
    let mut out = format!("Berhasil menulis {} byte ke {}", content.len(), p.display());
    if !diff.is_empty() {
        out.push_str("\n");
        out.push_str(&diff);
    }
    Ok(ToolResult { success: true, output: out })
}

/// Ganti blok teks. Cocok persis dulu; bila gagal, cocokkan per baris dengan
/// mengabaikan spasi di awal/akhir baris agar model tidak perlu menyalin
/// indentasi dengan tepat. Baris kosong di dalam blok dilewati saat mencocokkan,
/// jadi `new` harus memuatnya bila ingin dipertahankan.
fn replace_fuzzy(content: &str, old: &str, new: &str) -> Option<String> {
    if let Some(pos) = content.find(old) {
        // Ganti satu kemunculan saja. Bila ada lagi, permintaannya ambigu.
        if content[pos + old.len()..].contains(old) {
            return None;
        }
        let mut out = String::with_capacity(content.len() + new.len());
        out.push_str(&content[..pos]);
        out.push_str(new);
        out.push_str(&content[pos + old.len()..]);
        return Some(out);
    }

    let old_lines: Vec<&str> = old.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    if old_lines.is_empty() {
        return None;
    }
    let content_lines: Vec<&str> = content.lines().collect();

    // Cari jendela baris yang isinya sama setelah di-trim.
    'outer: for start in 0..content_lines.len() {
        if content_lines[start].trim() != old_lines[0] {
            continue;
        }
        let mut idx = 0;
        let mut line_no = start;
        // Mencocokkan hanya baris yang tidak kosong, melewati baris kosong.
        while idx < old_lines.len() {
            if line_no >= content_lines.len() {
                continue 'outer;
            }
            let trimmed = content_lines[line_no].trim();
            if trimmed.is_empty() {
                line_no += 1;
                continue;
            }
            if trimmed != old_lines[idx] {
                continue 'outer;
            }
            idx += 1;
            line_no += 1;
        }

        // Pertahankan gaya akhir baris berkas asli (CRLF di Windows).
        let nl = if content.contains("\r\n") { "\r\n" } else { "\n" };

        let mut out = String::new();
        for l in &content_lines[..start] {
            out.push_str(l);
            out.push_str(nl);
        }
        out.push_str(new);
        if !new.ends_with('\n') {
            out.push_str(nl);
        }
        for l in &content_lines[line_no..] {
            out.push_str(l);
            out.push_str(nl);
        }
        if !content.ends_with('\n') && out.ends_with('\n') {
            out.pop();
        }
        return Some(out);
    }
    None
}

fn edit_file(args: Value, allow_outside: bool) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' diperlukan untuk tool edit"))?;
    let old_str = args
        .get("old_string")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'old_string' diperlukan untuk tool edit"))?;
    let new_str = args
        .get("new_string")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'new_string' diperlukan untuk tool edit"))?;
    if old_str.is_empty() {
        return Err(anyhow::anyhow!(
            "old_string kosong; sebutkan teks yang ingin diganti"
        ));
    }

    let p = validate_path(path, allow_outside)?;

    let mut content = std::fs::read_to_string(&p)
        .with_context(|| format!("Gagal membaca {}", p.display()))?;

    let updated = replace_fuzzy(&content, old_str, new_str).ok_or_else(|| {
        anyhow::anyhow!(
            "Teks lama tidak ditemukan, atau muncul lebih dari sekali, di {}. \
             Tambahkan konteks agar tepat satu tempat.",
            p.display()
        )
    })?;

    let previous = content.clone();
    record_backup(&p, Some(&previous))?;
    content = updated;
    std::fs::write(&p, &content).with_context(|| format!("Gagal menulis {}", p.display()))?;

    let diff = simple_diff(&previous, &content, 40);
    let mut out = format!("Berhasil mengedit {}", p.display());
    if !diff.is_empty() {
        out.push_str("\n");
        out.push_str(&diff);
    }
    Ok(ToolResult { success: true, output: out })
}

fn list_dir(args: Value, allow_outside: bool) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or(".");
    let p = validate_path(path, allow_outside)?;
    let mut entries: Vec<String> = std::fs::read_dir(&p)
        .with_context(|| format!("Gagal membaca direktori {}", p.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    entries.sort();
    Ok(ToolResult {
        success: true,
        output: entries.join("\n"),
    })
}

fn grep_files(args: Value, allow_outside: bool) -> Result<ToolResult> {
    let pattern = args
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'pattern' diperlukan untuk tool grep"))?;
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let p = validate_path(path, allow_outside)?;

    let re = regex::Regex::new(pattern).map_err(|e| anyhow::anyhow!("Regex tidak valid: {e}"))?;
    let mut results: Vec<String> = Vec::new();

    // Telusuri rekursif, lewati direktori berat yang tidak berguna untuk pencarian kode.
    const SKIP_DIRS: [&str; 7] = [".git", "target", "node_modules", ".harness", "dist", "build", ".legus"];
    const MAX_DEPTH: usize = 12;
    const MAX_RESULTS: usize = 200;

    fn walk(
        dir: &std::path::Path,
        re: &regex::Regex,
        results: &mut Vec<String>,
        depth: usize,
    ) {
        if depth > MAX_DEPTH || results.len() >= MAX_RESULTS {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            if results.len() >= MAX_RESULTS {
                return;
            }
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).ok();
            if meta.as_ref().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                continue;
            }
            if path.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                walk(&path, re, results, depth + 1);
            } else if path.is_file() {
                // Lewati berkas besar: grep bukan pembaca log.
                if meta.as_ref().map(|m| m.len()).unwrap_or(0) > 512 * 1024 {
                    continue;
                }
                let Ok(content) = std::fs::read_to_string(&path) else { continue };
                for (i, line) in content.lines().enumerate() {
                    if re.is_match(line) {
                        results.push(format!("{}:{}: {}", path.display(), i + 1, line));
                        if results.len() >= MAX_RESULTS {
                            return;
                        }
                    }
                }
            }
        }
    }

    walk(&p, &re, &mut results, 0);

    Ok(ToolResult {
        success: true,
        output: if results.is_empty() {
            "Tidak ada kecocokan.".to_string()
        } else {
            results.join("\n")
        },
    })
}

/// Subperintah git yang diizinkan. Operasi destruktif dan yang mengubah
/// remote sengaja tidak ada di daftar.
const GIT_ALLOWED: [&str; 8] = ["status", "diff", "log", "show", "add", "commit", "branch", "rev-parse"];

/// Flag yang bisa menghapus riwayat atau menulis ke berkas.
const GIT_BLOCKED: [&str; 6] = ["-D", "-d", "-f", "--force", "--output", "--no-verify"];

fn git_tool(args: Value, _allow_outside: bool) -> Result<ToolResult> {
    let list = args
        .get("args")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("'args' (array string) diperlukan untuk tool git"))?;

    let mut argv: Vec<String> = Vec::new();
    for a in list {
        let s = a
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("setiap argumen git harus string"))?;
        // Tolak argumen yang bisa menyuntik perintah atau menimpa berkas.
        if s.contains(|c: char| ";&|`$><\n".contains(c)) {
            return Err(anyhow::anyhow!("argumen git tidak aman: {s}"));
        }
        argv.push(s.to_string());
    }

    if let Some(bad) = argv
        .iter()
        .find(|a| GIT_BLOCKED.contains(&a.as_str()) || a.starts_with("--output="))
    {
        return Err(anyhow::anyhow!("flag git tidak diizinkan: {bad}"));
    }

    let Some(sub) = argv.first() else {
        return Err(anyhow::anyhow!("argumen git kosong"));
    };
    if !GIT_ALLOWED.contains(&sub.as_str()) {
        return Err(anyhow::anyhow!(
            "subperintah git '{sub}' tidak diizinkan. Yang boleh: {}",
            GIT_ALLOWED.join(", ")
        ));
    }

    let output = std::process::Command::new("git")
        .args(&argv)
        .output()
        .map_err(|e| anyhow::anyhow!("Gagal menjalankan git: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut out = String::new();
    if !stdout.trim().is_empty() {
        out.push_str(stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        if !out.is_empty() {
            out.push_str("\n--- STDERR ---\n");
        }
        out.push_str(stderr.trim_end());
    }

    Ok(ToolResult {
        success: output.status.success(),
        output: if out.is_empty() { "(tidak ada output)".to_string() } else { out },
    })
}

/// Pola perintah yang selalu ditolak, bahkan setelah user mengizinkan shell.
const BASH_BLOCKED: [&str; 11] = [
    // Unix
    "rm -rf /",
    "mkfs",
    "dd if=",
    ":(){",
    "shutdown",
    "reboot",
    "> /dev/sd",
    // Windows
    "format c:",
    "del /f /s /q c:",
    "rd /s /q c:",
    "rmdir /s /q c:",
];

/// Program shell dan flag yang dipakai platform ini.
pub fn shell_command() -> (&'static str, &'static str) {
    if cfg!(target_os = "windows") {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    }
}

/// Proses latar yang pernah dijalankan: pid -> (berkas log, proses).
struct BgProc {
    log: std::path::PathBuf,
    child: std::process::Child,
}

fn bg_processes() -> &'static std::sync::Mutex<std::collections::HashMap<u32, BgProc>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u32, BgProc>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// True bila nama env kemungkinan berisi kredensial.
fn sensitive_env(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL"]
        .iter()
        .any(|needle| k.contains(needle))
}

/// Buang variabel env sensitif agar perintah shell tidak melihat kredensial.
fn scrub_env(cmd: &mut std::process::Command) {
    for (key, _) in std::env::vars() {
        if sensitive_env(&key) {
            cmd.env_remove(&key);
        }
    }
}

/// Jalankan perintah di latar, output ke berkas log, kembalikan pid.
fn run_bash_background(command: &str) -> Result<ToolResult> {
    use std::process::Stdio;
    let (shell, flag) = shell_command();

    let dir = std::path::PathBuf::from(".legus");
    std::fs::create_dir_all(&dir)?;
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // Satu berkas log per perintah, agar output perintah lain tidak menimpanya.
    let log = dir.join(format!("bg-{}-{}.log", std::process::id(), seq));
    let file = std::fs::File::create(&log)?;
    let file_err = file.try_clone()?;

    let mut bg = std::process::Command::new(shell);
    bg.arg(flag)
        .arg(command)
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(file_err))
        .stdin(Stdio::null());
    scrub_env(&mut bg);
    let child = bg
        .spawn()
        .map_err(|e| anyhow::anyhow!("Gagal menjalankan perintah latar: {e}"))?;

    let pid = child.id();
    if let Ok(mut map) = bg_processes().lock() {
        map.insert(pid, BgProc { log, child });
    }

    Ok(ToolResult {
        success: true,
        output: format!(
            "Berjalan di latar: pid {pid}. Baca output dengan tool logs {{\"pid\": {pid}}}."
        ),
    })
}

/// Baca output proses latar terakhir.
fn background_logs(args: Value, _allow_outside: bool) -> Result<ToolResult> {
    let pid = args
        .get("pid")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| anyhow::anyhow!("'pid' diperlukan untuk tool logs"))? as u32;

    let (status, log) = {
        let mut map = bg_processes()
            .lock()
            .map_err(|_| anyhow::anyhow!("Daftar proses latar rusak"))?;
        let proc = map
            .get_mut(&pid)
            .ok_or_else(|| anyhow::anyhow!("Proses latar {pid} tidak dikenal"))?;
        let status = match proc.child.try_wait() {
            Ok(Some(s)) => match s.code() {
                Some(code) => format!("selesai (kode {code})"),
                None => "selesai (dihentikan sinyal)".to_string(),
            },
            Ok(None) => "masih berjalan".to_string(),
            Err(e) => format!("status tidak diketahui: {e}"),
        };
        (status, proc.log.clone())
    };

    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let tail: Vec<&str> = lines.iter().rev().take(100).rev().copied().collect();

    let mut out = format!("status: {status}\n");
    if tail.is_empty() {
        out.push_str("(belum ada output)");
    } else {
        out.push_str(&tail.join("\n"));
    }

    Ok(ToolResult {
        success: true,
        output: out,
    })
}

/// Berkas daftar tugas per proyek.
const TODO_FILE: &str = ".legus/todos.json";

/// Ganti seluruh daftar tugas dan kembalikan ringkasannya.
fn todo_tool(args: Value, _allow_outside: bool) -> Result<ToolResult> {
    let items = args
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("'items' (array) diperlukan untuk tool todo"))?;

    let mut saved: Vec<Value> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let text = item
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            return Err(anyhow::anyhow!("item {} tidak punya teks", i + 1));
        }
        let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("todo");
        if !matches!(status, "todo" | "doing" | "done") {
            return Err(anyhow::anyhow!("status '{status}' tidak dikenal"));
        }
        saved.push(serde_json::json!({ "text": text, "status": status }));
    }

    if let Some(parent) = std::path::Path::new(TODO_FILE).parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = format!("{}\n", serde_json::to_string_pretty(&saved)?);
    std::fs::write(TODO_FILE, body)?;

    let mut out = format!("{} tugas disimpan\n", saved.len());
    for item in &saved {
        let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("todo");
        let text = item.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let mark = match status {
            "done" => "✓",
            "doing" => "▶",
            _ => "·",
        };
        out.push_str(&format!("{mark} {text}\n"));
    }

    Ok(ToolResult {
        success: true,
        output: out.trim_end().to_string(),
    })
}

/// Batas panjang output yang dikembalikan ke model.
const BASH_MAX_OUTPUT: usize = 20_000;

/// Dinyalakan saat pengguna membatalkan agen agar perintah shell ikut berhenti.
static CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hentikan perintah shell yang sedang berjalan (dipanggil TUI saat esc/keluar).
pub fn cancel_running() {
    CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Jalankan perintah shell. Pemeriksaan izin dilakukan di runtime sebelum
/// fungsi ini dipanggil.
fn run_bash(args: Value, _allow_outside: bool) -> Result<ToolResult> {
    let command = args
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'command' diperlukan untuk tool bash"))?;

    let lowered = command.to_lowercase();
    for bad in BASH_BLOCKED {
        if lowered.contains(bad) {
            return Err(anyhow::anyhow!(
                "perintah ditolak karena berbahaya (mengandung '{bad}')"
            ));
        }
    }

    if args
        .get("background")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return run_bash_background(command);
    }

    /// Batas waktu satu perintah shell.
    const BASH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

    // Permintaan baru mulai dengan tanda batal bersih.
    CANCEL.store(false, std::sync::atomic::Ordering::SeqCst);

    let (shell, flag) = shell_command();
    let mut cmd = std::process::Command::new(shell);
    cmd.arg(flag)
        .arg(command)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    scrub_env(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("Gagal menjalankan perintah: {e}"))?;

    // Baca kedua pipe selama perintah berjalan. Tanpa ini, output melebihi
    // kapasitas pipe (~64 KB) membuat child berhenti menulis dan terlihat hang.
    fn drain<R: std::io::Read + Send + 'static>(src: R) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut src = src;
            let mut keep: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match src.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        // Sisanya tetap dibaca agar child tidak tersendat.
                        if keep.len() < BASH_MAX_OUTPUT {
                            let want = (BASH_MAX_OUTPUT - keep.len()).min(n);
                            keep.extend_from_slice(&chunk[..want]);
                        }
                    }
                    Err(_) => break,
                }
            }
            keep
        })
    }
    let h_out = child.stdout.take().map(|s| drain(s));
    let h_err = child.stderr.take().map(|s| drain(s));

    let deadline = std::time::Instant::now() + BASH_TIMEOUT;
    let mut timed_out = false;
    let mut cancelled = false;
    loop {
        if CANCEL.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = child.kill();
            cancelled = true;
            break;
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(e) => return Err(anyhow::anyhow!("Gagal menunggu perintah: {e}")),
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            timed_out = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let status = child
        .wait()
        .map_err(|e| anyhow::anyhow!("Gagal menunggu perintah: {e}"))?;
    let stdout_bytes = h_out.map(|h| h.join().unwrap_or_default()).unwrap_or_default();
    let stderr_bytes = h_err.map(|h| h.join().unwrap_or_default()).unwrap_or_default();

    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    let mut out = String::new();
    if !stdout.trim().is_empty() {
        out.push_str(stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        if !out.is_empty() {
            out.push_str("\n--- STDERR ---\n");
        }
        out.push_str(stderr.trim_end());
    }

    if timed_out {
        out.push_str("\n--- DIHENTIKAN: melewati batas 60 detik ---");
    }
    if cancelled {
        out.push_str("\n--- DIBATALKAN ---");
    }
    if out.chars().count() > BASH_MAX_OUTPUT {
        let cut: String = out.chars().take(BASH_MAX_OUTPUT).collect();
        out = format!("{cut}\n--- output dipotong di 20.000 karakter ---");
    }

    Ok(ToolResult {
        success: status.success() && !timed_out && !cancelled,
        output: if out.is_empty() { "(tidak ada output)".to_string() } else { out },
    })
}

/// Direktori yang dilewati saat glob maupun grep.
/// Dibandingkan setelah pemisah path diseragamkan, agar berlaku di Windows juga.
fn is_skipped_path(path: &str) -> bool {
    const SKIP: [&str; 6] = [
        "/.git/",
        "/target/",
        "/node_modules/",
        "/.harness/",
        "/dist/",
        "/.legus/",
    ];
    let normalized = format!("/{}", path.replace('\\', "/"));
    SKIP.iter().any(|k| normalized.contains(k))
}

/// Cari berkas berdasarkan pola glob, misal `**/*.rs`.
fn glob_tool(args: Value, allow_outside: bool) -> Result<ToolResult> {
    let pattern = args
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'pattern' diperlukan untuk tool glob"))?;

    if !allow_outside
        && (pattern.starts_with('/')
            || pattern.contains("..")
            || std::path::Path::new(pattern).is_absolute())
    {
        return Err(anyhow::anyhow!(
            "pola glob keluar folder kerja; pakai preset hurricane bila memang perlu"
        ));
    }

    const MAX: usize = 200;

    let mut out: Vec<String> = Vec::new();
    let entries = glob::glob(pattern)
        .map_err(|e| anyhow::anyhow!("Pola glob tidak valid: {e}"))?;

    for entry in entries.flatten() {
        let s = entry.to_string_lossy().to_string();
        // Direktori ikut dikembalikan: pola seperti `crates/*` memang
        // menunjuk direktori, dan agent butuh melihat struktur.
        if is_skipped_path(&s) {
            continue;
        }
        out.push(s);
        if out.len() >= MAX {
            break;
        }
    }
    out.sort();

    Ok(ToolResult {
        success: true,
        output: if out.is_empty() {
            "Tidak ada berkas yang cocok.".to_string()
        } else {
            out.join("\n")
        },
    })
}

pub fn default_tools() -> ToolRegistry {
    let mut registry = ToolRegistry::new();

    registry.register(
        ToolDef {
            name: "read".to_string(),
            description: "Membaca isi berkas dari sistem berkas".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur berkas yang akan dibaca" }
                },
                "required": ["path"]
            }),
        },
        Box::new(read_file),
    );

    registry.register(
        ToolDef {
            name: "write".to_string(),
            description: "Menulis konten ke berkas (membuat direktori induk jika perlu)".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur berkas yang akan ditulis" },
                    "content": { "type": "string", "description": "Konten berkas" }
                },
                "required": ["path", "content"]
            }),
        },
        Box::new(write_file),
    );

    registry.register(
        ToolDef {
            name: "edit".to_string(),
            description: "Mengganti teks lama dengan teks baru dalam sebuah berkas".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur berkas yang akan diedit" },
                    "old_string": { "type": "string", "description": "Teks lama yang akan diganti" },
                    "new_string": { "type": "string", "description": "Teks baru sebagai pengganti" }
                },
                "required": ["path", "old_string", "new_string"]
            }),
        },
        Box::new(edit_file),
    );

    registry.register(
        ToolDef {
            name: "ls".to_string(),
            description: "Daftar isi direktori".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur direktori (default: '.')" }
                },
            }),
        },
        Box::new(list_dir),
    );

    registry.register(
        ToolDef {
            name: "grep".to_string(),
            description: "Cari pola teks dalam berkas di sebuah direktori".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Pola regex yang dicari" },
                    "path": { "type": "string", "description": "Jalur direktori (default: '.')" }
                },
                "required": ["pattern"]
            }),
        },
        Box::new(grep_files),
    );

    registry.register(
        ToolDef {
            name: "task".to_string(),
            description: "Jalankan subagent dengan konteks terpisah untuk riset atau tugas baca. Hasil akhirnya dikembalikan.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "description": { "type": "string", "description": "Ringkasan singkat tugas" },
                    "prompt": { "type": "string", "description": "Instruksi lengkap untuk subagent" }
                },
                "required": ["description", "prompt"]
            }),
        },
        Box::new(|_, _| Err(anyhow::anyhow!("tool task dijalankan oleh agent runtime"))),
    );

    registry.register(
        ToolDef {
            name: "git".to_string(),
            description: "Jalankan perintah git yang aman (status, diff, log, show, add, commit, branch, rev-parse)".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Argumen git, misal [\"status\", \"--short\"]"
                    }
                },
                "required": ["args"]
            }),
        },
        Box::new(git_tool),
    );

    registry.register(
        ToolDef {
            name: "bash".to_string(),
            description: "Jalankan perintah shell. Butuh izin pengguna; perintah berbahaya selalu ditolak.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Perintah shell yang dijalankan" },
                    "background": {
                        "type": "boolean",
                        "description": "Jalankan di latar, output dibaca lewat tool logs"
                    }
                },
                "required": ["command"]
            }),
        },
        Box::new(run_bash),
    );

    registry.register(
        ToolDef {
            name: "glob".to_string(),
            description: "Cari berkas dengan pola glob, misal **/*.rs".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Pola glob relatif terhadap direktori kerja" }
                },
                "required": ["pattern"]
            }),
        },
        Box::new(glob_tool),
    );

    for (name, description) in [
        (
            "definition",
            "Lompat ke definisi simbol pada posisi tertentu (butuh server LSP di legus.json)",
        ),
        (
            "references",
            "Cari semua referensi simbol pada posisi tertentu (butuh server LSP)",
        ),
        (
            "diagnostics",
            "Ambil diagnostik/error berkas dari server LSP",
        ),
    ] {
        registry.register(
            ToolDef {
                name: name.to_string(),
                description: description.to_string(),
                parameters: if name == "diagnostics" {
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "description": "Berkas yang diperiksa" }
                        },
                        "required": ["path"]
                    })
                } else {
                    serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "description": "Berkas sumber" },
                            "line": { "type": "integer", "description": "Nomor baris 1-based" },
                            "column": { "type": "integer", "description": "Kolom 1-based" },
                            "include_declaration": {
                                "type": "boolean",
                                "description": "Hanya references: sertakan deklarasi"
                            }
                        },
                        "required": ["path", "line", "column"]
                    })
                },
            },
            Box::new(|_, _| {
                Err(anyhow::anyhow!(
                    "tool LSP dijalankan oleh agent runtime"
                ))
            }),
        );
    }

    registry.register(
        ToolDef {
            name: "logs".to_string(),
            description: "Baca output proses latar yang dijalankan lewat bash background".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pid": { "type": "integer", "description": "PID yang dikembalikan tool bash" }
                },
                "required": ["pid"]
            }),
        },
        Box::new(background_logs),
    );

    registry.register(
        ToolDef {
            name: "todo".to_string(),
            description: "Simpan daftar tugas proyek; kirim seluruh daftar setiap kali berubah"
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "items": {
                        "type": "array",
                        "description": "Seluruh daftar tugas",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string" },
                                "status": {
                                    "type": "string",
                                    "enum": ["todo", "doing", "done"]
                                }
                            },
                            "required": ["text"]
                        }
                    }
                },
                "required": ["items"]
            }),
        },
        Box::new(todo_tool),
    );

    registry.register(
        ToolDef {
            name: "webfetch".to_string(),
            description: "Ambil isi halaman web publik dan kembalikan teksnya".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL http atau https" }
                },
                "required": ["url"]
            }),
        },
        Box::new(|_, _| {
            Err(anyhow::anyhow!(
                "tool webfetch dijalankan oleh agent runtime"
            ))
        }),
    );

    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn test_background_bash_and_logs() {
        let started = run_bash(
            serde_json::json!({"command": "echo halo-bg; sleep 30", "background": true}),
            false,
        )
        .unwrap();
        assert!(started.output.contains("pid"), "output: {}", started.output);

        let pid: u32 = started
            .output
            .split("pid ")
            .nth(1)
            .and_then(|s| s.split(['.', ',', ' ']).next())
            .and_then(|s| s.trim().parse().ok())
            .unwrap();

        std::thread::sleep(std::time::Duration::from_millis(600));
        let logs = background_logs(serde_json::json!({"pid": pid}), false).unwrap();
        assert!(logs.output.contains("halo-bg"), "output: {}", logs.output);

        let _ = std::process::Command::new("kill").arg(pid.to_string()).output();
        let _ = std::fs::remove_dir_all(".legus");
    }

    #[test]
    fn test_edit_rejects_empty_old_string() {
        let path = "edit_empty_test.txt";
        std::fs::write(path, "isi asli").unwrap();
        let r = edit_file(
            serde_json::json!({"path": path, "old_string": "", "new_string": "x"}),
            false,
        );
        assert!(r.is_err(), "edit dengan old_string kosong harus ditolak");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "isi asli");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_write_refuses_to_clobber_unreadable_file() {
        let path = "binary_guard_test.bin";
        std::fs::write(path, [0xffu8, 0xfe, 0x00, 0x01]).unwrap();
        let r = write_file(
            serde_json::json!({"path": path, "content": "teks"}),
            false,
        );
        assert!(r.is_err(), "berkas tak terbaca harus membatalkan write");
        assert_eq!(std::fs::read(path).unwrap(), vec![0xff, 0xfe, 0x00, 0x01]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_write_still_overwrites_text_file() {
        let path = "text_overwrite_test.txt";
        std::fs::write(path, "lama").unwrap();
        let r = write_file(serde_json::json!({"path": path, "content": "baru"}), false).unwrap();
        assert!(r.success);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "baru");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_validate_path_rejects_backup_dir() {
        assert!(validate_path(".legus/backups.jsonl", false).is_err());
    }

    #[test]
    fn test_undo_rejects_absolute_path_from_log() {
        let log = ".legus/t_abs.jsonl";
        let _ = std::fs::remove_file(log);
        std::fs::create_dir_all(".legus").ok();
        record_backup_at(
            std::path::Path::new("/tmp/di_luar.txt"),
            Some("x"),
            log,
        )
        .unwrap();
        assert!(undo_last_at(log).is_err(), "path absolut harus ditolak");
        let _ = std::fs::remove_file(log);
    }

    #[test]
    fn test_replace_fuzzy_exact_match() {
        let out = replace_fuzzy("a\nb\nc\n", "b", "B").unwrap();
        assert_eq!(out, "a\nB\nc\n");
    }

    #[test]
    fn test_replace_fuzzy_ignores_indentation() {
        let content = "fn main() {\n    let x = 1;\n    let y = 2;\n}\n";
        // Model mengirim tanpa indentasi yang sama.
        let old = "let x = 1;\nlet y = 2;";
        let new = "    let x = 10;\n    let y = 20;";
        let out = replace_fuzzy(content, old, new).unwrap();
        assert!(out.contains("let x = 10;"));
        assert!(!out.contains("let x = 1;"));
        assert!(out.starts_with("fn main() {"));
        assert!(out.trim_end().ends_with('}'));
    }

    #[test]
    fn test_replace_fuzzy_preserves_crlf() {
        let content = "a\r\nb\r\nc\r\n";
        let out = replace_fuzzy(content, "b", "B").unwrap();
        assert!(out.contains("\r\n"), "CRLF harus dipertahankan");
        assert!(out.contains("B"));
    }

    #[test]
    fn test_replace_fuzzy_returns_none_when_absent() {
        assert!(replace_fuzzy("abc\n", "zzz", "yyy").is_none());
    }

    #[test]
    fn test_simple_diff_shows_changed_lines() {
        let d = simple_diff("a\nb\nc\n", "a\nB\nc\n", 10);
        assert!(d.contains("- b"));
        assert!(d.contains("+ B"));
        assert!(!d.contains("- a"));
    }

    #[test]
    fn test_simple_diff_empty_when_same() {
        assert_eq!(simple_diff("x\ny\n", "x\ny\n", 10), "");
    }

    #[test]
    fn test_undo_restores_previous_content() {
        let log = ".legus/t1.jsonl";
        let _ = std::fs::remove_file(log);
        let path = "undo_test.txt";
        std::fs::write(path, "isi lama\n").unwrap();
        record_backup_at(std::path::Path::new(path), Some("isi lama\n"), log).unwrap();
        std::fs::write(path, "isi baru\n").unwrap();

        undo_last_at(log).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "isi lama\n");
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(log);
    }

    #[test]
    fn test_undo_deletes_file_that_was_created() {
        let log = ".legus/t2.jsonl";
        let _ = std::fs::remove_file(log);
        let path = "undo_new.txt";
        let _ = std::fs::remove_file(path);
        record_backup_at(std::path::Path::new(path), None, log).unwrap();
        std::fs::write(path, "baru\n").unwrap();

        undo_last_at(log).unwrap();
        assert!(!std::path::Path::new(path).exists());
        let _ = std::fs::remove_file(log);
    }

    #[test]
    fn test_glob_finds_rust_files_and_skips_target() {
        let r = glob_tool(serde_json::json!({"pattern": "**/*.rs"}), false).unwrap();
        assert!(r.success);
        // Test berjalan di direktori crate, jadi path relatif ke sana.
        assert!(r.output.contains("lib.rs"), "output: {}", r.output);
        assert!(!r.output.contains("target/"));
    }

    #[test]
    fn test_is_skipped_handles_both_separators() {
        assert!(is_skipped_path("target/debug/app"));
        assert!(is_skipped_path("target\\debug\\app"));
        assert!(is_skipped_path("crates/.git/config"));
        assert!(!is_skipped_path("crates/legus-cli/src/main.rs"));
    }

    #[test]
    fn test_glob_includes_directories() {
        let r = glob_tool(serde_json::json!({"pattern": "*"}), false).unwrap();
        assert!(r.success);
        assert!(r.output.contains("src"), "output: {}", r.output);
    }

    #[test]
    fn test_glob_rejects_bad_pattern() {
        let r = glob_tool(serde_json::json!({"pattern": "["}), false);
        assert!(r.is_err());
    }

    #[test]
    fn test_shell_command_matches_platform() {
        let (prog, flag) = shell_command();
        if cfg!(target_os = "windows") {
            assert_eq!((prog, flag), ("cmd", "/C"));
        } else {
            assert_eq!((prog, flag), ("sh", "-c"));
        }
    }

    #[test]
    fn test_bash_rejects_blocked_command() {
        let r = run_bash(serde_json::json!({"command": "rm -rf /"}), false);
        assert!(r.is_err());
        assert!(r.unwrap_err().to_string().contains("berbahaya"));
    }

    #[test]
    fn test_bash_runs_plain_command() {
        let r = run_bash(serde_json::json!({"command": "echo halo"}), false).unwrap();
        assert!(r.success);
        assert!(r.output.contains("halo"));
    }

    #[test]
    fn test_git_rejects_destructive_flags() {
        assert!(git_tool(serde_json::json!({"args": ["branch", "-D", "main"]}), false).is_err());
        assert!(git_tool(serde_json::json!({"args": ["diff", "--output=out.txt"]}), false).is_err());
        // Flag aman tetap lolos.
        assert!(git_tool(serde_json::json!({"args": ["status", "--short"]}), false).is_ok());
    }

    #[test]
    fn test_glob_rejects_parent_pattern() {
        assert!(glob_tool(serde_json::json!({"pattern": "../**/*.rs"}), false).is_err());
        assert!(glob_tool(serde_json::json!({"pattern": "/etc/**"}), false).is_err());
        // Pola biasa tetap lolos.
        assert!(glob_tool(serde_json::json!({"pattern": "**/*.rs"}), false).is_ok());
    }

    #[test]
    fn test_git_rejects_disallowed_subcommand() {
        let r = git_tool(serde_json::json!({"args": ["push", "origin", "main"]}), false);
        assert!(r.is_err());
        assert!(r.unwrap_err().to_string().contains("tidak diizinkan"));
    }

    #[test]
    fn test_git_rejects_shell_metacharacters() {
        let r = git_tool(serde_json::json!({"args": ["status", ";rm -rf /"]}), false);
        assert!(r.is_err());
    }

    #[test]
    fn test_git_status_runs_in_repo() {
        let r = git_tool(serde_json::json!({"args": ["rev-parse", "--is-inside-work-tree"]}), false).unwrap();
        assert!(r.output.contains("true"));
    }

    #[test]
    fn test_validate_path_rejects_absolute() {
        let result = validate_path("/etc/passwd", false);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_path_rejects_rooted_paths() {
        // Di Windows, "/etc/passwd" tidak dianggap absolut oleh
        // is_absolute() tetapi tetap berakar ke drive aktif.
        assert!(validate_path("/etc/passwd", false).is_err());
        if cfg!(target_os = "windows") {
            assert!(validate_path(r"\Windows\system.ini", false).is_err());
            assert!(validate_path(r"C:\Windows\system.ini", false).is_err());
        }
    }

    #[test]
    fn test_validate_path_allows_outside_when_permitted() {
        // Preset hurricane melepas batas folder.
        assert!(validate_path("/etc/hosts", true).is_ok());
        assert!(validate_path("../luar.txt", true).is_ok());
    }

    #[test]
    fn test_validate_path_rejects_parent_dir() {
        let result = validate_path("../etc/passwd", false);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_path_rejects_nested_parent_dir() {
        let result = validate_path("foo/../../etc/passwd", false);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_path_allows_relative() {
        let result = validate_path("foo/bar.txt", false);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), PathBuf::from("foo/bar.txt"));
    }

    #[test]
    fn test_validate_path_allows_current_dir() {
        let result = validate_path(".", false);
        assert!(result.is_ok());
    }

    #[test]
    fn test_todo_writes_and_formats() {
        let r = todo_tool(
            serde_json::json!({"items": [{"text": "tulis test", "status": "doing"}]}),
            false,
        )
        .unwrap();
        assert!(r.output.contains("tulis test"));

        let saved = std::fs::read_to_string(".legus/todos.json").unwrap();
        assert!(saved.contains("doing"));
        let _ = std::fs::remove_file(".legus/todos.json");
    }

    #[test]
    fn test_todo_rejects_empty_text() {
        let r = todo_tool(serde_json::json!({"items": [{"text": "  "}]}), false);
        assert!(r.is_err());
    }

    #[test]
    fn test_sensitive_env_names() {
        assert!(sensitive_env("OPENAI_API_KEY"));
        assert!(sensitive_env("GH_TOKEN"));
        assert!(sensitive_env("db_password"));
        assert!(!sensitive_env("PATH"));
        assert!(!sensitive_env("HOME"));
    }

    #[test]
    fn test_read_file_caps_large_file() {
        let path = "legus_test_big.txt";
        std::fs::write(path, "x".repeat(1024 * 1024 + 100)).unwrap();
        let r = read_file(serde_json::json!({"path": path}), false).unwrap();
        assert!(r.output.len() <= 1024 * 1024 + 200, "isi harus dipotong");
        assert!(r.output.contains("lebih dari 1 MB"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_edit_rejects_ambiguous_match() {
        let path = "legus_test_ambig.txt";
        std::fs::write(path, "a\nb\na\nb\n").unwrap();
        let r = edit_file(
            serde_json::json!({"path": path, "old_string": "a\nb", "new_string": "c"}),
            false,
        );
        assert!(r.is_err(), "dua kemunculan harus ditolak");
        let _ = std::fs::remove_file(path);
    }
}
