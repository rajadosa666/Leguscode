//! Klien LSP minimal: JSON-RPC 2.0 di atas stdio dengan framing Content-Length.
//!
//! Satu proses server per bahasa, dijalankan saat pertama dibutuhkan.
//! Yang didukung hanya yang dipakai tool: definition, references, diagnostik.

use anyhow::{bail, Context, Result};
use legus_config::LspServerConfig;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Batas waktu satu permintaan LSP.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Berapa lama menunggu diagnostik setelah berkas dibuka atau diubah.
const DIAG_WAIT: Duration = Duration::from_millis(1200);

pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    /// Diagnostik terakhir per uri, sudah diformat menjadi baris teks.
    diagnostics: HashMap<String, Vec<String>>,
    /// Versi dokumen yang sudah dibuka; dipakai untuk didChange.
    versions: HashMap<String, i64>,
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Ubah path menjadi URI file:// yang dimengerti LSP.
pub fn path_to_uri(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut s = abs.to_string_lossy().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    let encoded = s.replace(' ', "%20");
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Ubah URI file:// kembali menjadi path biasa.
pub fn uri_to_path(uri: &str) -> String {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let decoded = rest.replace("%20", " ");
    // Windows: file:///C:/x -> C:/x
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' {
        decoded[1..].to_string()
    } else {
        decoded
    }
}

/// Lokasi hasil LSP menjadi `path:baris:kolom` relatif terhadap root bila bisa.
fn format_locations(result: &Value, root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let root_str = root.to_string_lossy().replace('\\', "/");
    let items: Vec<&Value> = match result {
        Value::Array(a) => a.iter().collect(),
        Value::Object(_) => vec![result],
        _ => Vec::new(),
    };

    for item in items {
        let uri = item
            .get("uri")
            .or_else(|| item.get("targetUri"))
            .and_then(|v| v.as_str());
        let Some(uri) = uri else { continue };
        let range = item.get("range").or_else(|| item.get("targetRange"));
        let start = range.and_then(|r| r.get("start"));
        let line = start.and_then(|s| s.get("line")).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
        let ch = start
            .and_then(|s| s.get("character"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            + 1;

        let mut path = uri_to_path(uri).replace('\\', "/");
        if let Some(rel) = path.strip_prefix(&format!("{root_str}/")) {
            path = rel.to_string();
        }
        out.push(format!("{path}:{line}:{ch}"));
    }
    out
}

impl LspClient {
    /// Jalankan server lalu lakukan handshake initialize.
    pub async fn start(cfg: &LspServerConfig, root: &Path) -> Result<Self> {
        let mut child = Command::new(&cfg.command)
            .args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("gagal menjalankan server LSP '{}'", cfg.command))?;

        let stdin = child.stdin.take().context("stdin server LSP tidak tersedia")?;
        let stdout = BufReader::new(child.stdout.take().context("stdout server LSP tidak tersedia")?);

        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            diagnostics: HashMap::new(),
            versions: HashMap::new(),
        };

        client
            .request(
                "initialize",
                json!({
                    "processId": Value::Null,
                    "rootUri": path_to_uri(root),
                    "capabilities": {},
                }),
            )
            .await?;
        client.notify("initialized", json!({})).await?;
        Ok(client)
    }

    async fn write_message(&mut self, value: &Value) -> Result<()> {
        let body = serde_json::to_vec(value)?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        self.stdin.write_all(header.as_bytes()).await?;
        self.stdin.write_all(&body).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    /// Baca satu pesan; `Ok(None)` bila server menutup stdout.
    async fn read_message(&mut self) -> Result<Option<Value>> {
        let mut length: usize = 0;
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).await?;
            if n == 0 {
                return Ok(None);
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                length = rest.trim().parse().unwrap_or(0);
            }
        }
        if length == 0 {
            return Ok(None);
        }
        let mut buf = vec![0u8; length];
        self.stdout.read_exact(&mut buf).await?;
        Ok(Some(serde_json::from_slice(&buf)?))
    }

    /// Simpan notifikasi yang relevan; saat ini hanya publishDiagnostics.
    fn handle_notification(&mut self, msg: &Value) {
        if msg.get("method").and_then(|m| m.as_str()) == Some("textDocument/publishDiagnostics") {
            let Some(params) = msg.get("params") else { return };
            let Some(uri) = params.get("uri").and_then(|u| u.as_str()) else { return };
            let mut list = Vec::new();
            if let Some(diags) = params.get("diagnostics").and_then(|d| d.as_array()) {
                for d in diags {
                    let line = d
                        .get("range")
                        .and_then(|r| r.get("start"))
                        .and_then(|s| s.get("line"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                        + 1;
                    let ch = d
                        .get("range")
                        .and_then(|r| r.get("start"))
                        .and_then(|s| s.get("character"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                        + 1;
                    let message = d.get("message").and_then(|m| m.as_str()).unwrap_or("");
                    list.push(format!("{line}:{ch} {message}"));
                }
            }
            self.diagnostics.insert(uri.to_string(), list);
        }
    }

    /// Kirim permintaan dan tunggu balasan dengan id yang cocok.
    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.write_message(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;

        loop {
            let msg = tokio::time::timeout(REQUEST_TIMEOUT, self.read_message())
                .await
                .with_context(|| format!("LSP tidak menjawab '{method}'"))??;
            let Some(msg) = msg else {
                bail!("server LSP berhenti sebelum menjawab '{method}'");
            };
            if msg.get("id").and_then(|v| v.as_i64()) == Some(id) {
                if let Some(err) = msg.get("error") {
                    bail!("LSP error pada '{method}': {err}");
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            self.handle_notification(&msg);
        }
    }

    pub async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.write_message(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    /// Beri tahu server isi berkas (didOpen atau didChange).
    pub async fn open_document(&mut self, path: &Path, language: &str) -> Result<()> {
        let uri = path_to_uri(path);
        let text = std::fs::read_to_string(path).unwrap_or_default();
        match self.versions.get(&uri).copied() {
            None => {
                self.versions.insert(uri.clone(), 1);
                self.notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": language,
                            "version": 1,
                            "text": text,
                        }
                    }),
                )
                .await
            }
            Some(v) => {
                let next = v + 1;
                self.versions.insert(uri.clone(), next);
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": uri, "version": next },
                        "contentChanges": [{ "text": text }],
                    }),
                )
                .await
            }
        }
    }

    /// Minta lokasi definisi pada posisi tertentu (baris dan kolom 0-based).
    pub async fn definition(&mut self, path: &Path, line: u32, character: u32) -> Result<Vec<String>> {
        let result = self
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": path_to_uri(path) },
                    "position": { "line": line, "character": character },
                }),
            )
            .await?;
        let root = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
        Ok(format_locations(&result, &root))
    }

    /// Daftar referensi pada posisi tertentu (baris dan kolom 0-based).
    pub async fn references(
        &mut self,
        path: &Path,
        line: u32,
        character: u32,
        include_declaration: bool,
    ) -> Result<Vec<String>> {
        let result = self
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": path_to_uri(path) },
                    "position": { "line": line, "character": character },
                    "context": { "includeDeclaration": include_declaration },
                }),
            )
            .await?;
        let root = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
        Ok(format_locations(&result, &root))
    }

    /// Tunggu sebentar lalu ambil diagnostik terakhir untuk berkas ini.
    pub async fn diagnostics(&mut self, path: &Path) -> Vec<String> {
        let uri = path_to_uri(path);
        let deadline = tokio::time::Instant::now() + DIAG_WAIT;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                break;
            }
            match tokio::time::timeout(left, self.read_message()).await {
                Ok(Ok(Some(msg))) => {
                    let is_ours = msg.get("method").and_then(|m| m.as_str())
                        == Some("textDocument/publishDiagnostics")
                        && msg.pointer("/params/uri").and_then(|u| u.as_str()) == Some(uri.as_str());
                    self.handle_notification(&msg);
                    if is_ours {
                        break;
                    }
                }
                _ => break,
            }
        }
        self.diagnostics.get(&uri).cloned().unwrap_or_default()
    }
}
