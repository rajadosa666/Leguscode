//! Klien MCP: JSON-RPC 2.0 lewat stdio (Content-Length) atau Streamable HTTP.
//!
//! Yang didukung: initialize, tools/list + tools/call, resources/list +
//! resources/read, prompts/list + prompts/get, pagination lewat nextCursor,
//! dan deteksi notifikasi notifications/*/list_changed.

use anyhow::{bail, Context, Result};
use legus_config::McpServerConfig;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Batas waktu satu permintaan MCP.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Versi protokol yang dikirim saat initialize.
const PROTOCOL_VERSION: &str = "2025-03-26";
/// Batas halaman agar server yang salah tidak membuat loop tanpa akhir.
const MAX_PAGES: usize = 20;

/// Satu tool yang diiklankan server.
#[derive(Debug, Clone)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

struct StdioTransport {
    /// Disimpan agar proses tetap hidup selama klien ada; kill_on_drop
    /// mematikannya saat struct ini dilepas.
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

struct HttpTransport {
    client: reqwest::Client,
    url: String,
    headers: HashMap<String, String>,
    session: Option<String>,
}

enum Transport {
    Stdio(StdioTransport),
    Http(HttpTransport),
}

pub struct McpClient {
    transport: Transport,
    next_id: i64,
    tools: Vec<McpTool>,
    has_resources: bool,
    has_prompts: bool,
    /// Ada notifikasi list_changed yang belum ditindaklanjuti.
    dirty: bool,
}

impl McpClient {
    /// Jalankan/hubungi server, handshake, lalu ambil daftar tool.
    pub async fn start(name: &str, cfg: &McpServerConfig) -> Result<Self> {
        let transport = if let Some(url) = cfg.url.as_deref().filter(|u| !u.trim().is_empty()) {
            Transport::Http(HttpTransport {
                client: reqwest::Client::builder()
                    .timeout(REQUEST_TIMEOUT)
                    .build()
                    .context("gagal membangun HTTP client untuk MCP")?,
                url: url.to_string(),
                headers: cfg.headers.clone(),
                session: None,
            })
        } else {
            let command = cfg
                .command
                .as_deref()
                .context("server MCP butuh 'command' (stdio) atau 'url' (HTTP)")?;
            let mut cmd = Command::new(command);
            cmd.args(&cfg.args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            for (k, v) in &cfg.env {
                cmd.env(k, v);
            }
            let mut child = cmd
                .spawn()
                .with_context(|| format!("gagal menjalankan server MCP '{name}'"))?;
            let stdin = child.stdin.take().context("stdin server MCP tidak tersedia")?;
            let stdout =
                BufReader::new(child.stdout.take().context("stdout server MCP tidak tersedia")?);
            Transport::Stdio(StdioTransport {
                _child: child,
                stdin,
                stdout,
            })
        };

        let mut client = Self {
            transport,
            next_id: 1,
            tools: Vec::new(),
            has_resources: false,
            has_prompts: false,
            dirty: false,
        };

        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "legus", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await
            .with_context(|| format!("server MCP '{name}' gagal initialize"))?;

        if let Some(caps) = init.get("capabilities") {
            client.has_resources = caps.get("resources").map(|v| !v.is_null()).unwrap_or(false);
            client.has_prompts = caps.get("prompts").map(|v| !v.is_null()).unwrap_or(false);
        }

        client.notify("notifications/initialized", json!({})).await?;
        client.refresh_tools().await?;
        Ok(client)
    }

    pub fn tools(&self) -> &[McpTool] {
        &self.tools
    }

    pub fn supports_resources(&self) -> bool {
        self.has_resources
    }

    pub fn supports_prompts(&self) -> bool {
        self.has_prompts
    }

    /// Ada notifikasi list_changed dari server yang belum ditindaklanjuti.
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Ambil ulang daftar tool, menelusuri semua halaman nextCursor.
    pub async fn refresh_tools(&mut self) -> Result<()> {
        let items = self.list_all("tools/list", "tools").await?;
        self.tools = items
            .iter()
            .filter_map(|t| {
                Some(McpTool {
                    name: t.get("name")?.as_str()?.to_string(),
                    description: t
                        .get("description")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                        .to_string(),
                    parameters: t
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"})),
                })
            })
            .collect();
        Ok(())
    }

    /// Minta semua halaman untuk sebuah method list.
    async fn list_all(&mut self, method: &str, key: &str) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self.request(method, params).await?;
            if let Some(arr) = res.get(key).and_then(|v| v.as_array()) {
                out.extend(arr.iter().cloned());
            }
            cursor = res
                .get("nextCursor")
                .and_then(|c| c.as_str())
                .filter(|c| !c.is_empty())
                .map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    // ── Transport ────────────────────────────────────────────────────────

    async fn write_stdio_message(&mut self, value: &Value) -> Result<()> {
        if let Transport::Stdio(t) = &mut self.transport {
            let body = serde_json::to_vec(value)?;
            t.stdin
                .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
                .await?;
            t.stdin.write_all(&body).await?;
            t.stdin.flush().await?;
        }
        Ok(())
    }

    async fn read_stdio_message(&mut self) -> Result<Option<Value>> {
        if let Transport::Stdio(t) = &mut self.transport {
            let mut length: usize = 0;
            loop {
                let mut line = String::new();
                if t.stdout.read_line(&mut line).await? == 0 {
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
            t.stdout.read_exact(&mut buf).await?;
            return Ok(Some(serde_json::from_slice(&buf)?));
        }
        Ok(None)
    }

    /// Kirim JSON-RPC ke HTTP dan kembalikan respons yang id-nya cocok.
    async fn http_request(&mut self, msg: &Value, id: i64) -> Result<Value> {
        let Transport::Http(t) = &mut self.transport else {
            unreachable!()
        };
        let mut req = t
            .client
            .post(&t.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL_VERSION);
        for (k, v) in &t.headers {
            req = req.header(k, v);
        }
        if let Some(session) = &t.session {
            req = req.header("mcp-session-id", session);
        }

        let mut resp = req
            .json(msg)
            .send()
            .await
            .context("gagal menghubungi server MCP HTTP")?;

        if let Some(session) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            t.session = Some(session.to_string());
        }

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("server MCP HTTP mengembalikan {status}: {}", text.trim());
        }

        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.contains("text/event-stream"))
            .unwrap_or(false);

        if is_sse {
            let mut buf = String::new();
            while let Some(chunk) = resp.chunk().await.context("gagal membaca stream MCP")? {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim().to_string();
                    buf.drain(..=pos);
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let Ok(v) = serde_json::from_str::<Value>(data.trim()) else {
                        continue;
                    };
                    if let Some(r) = self.match_response(&v, id) {
                        return r;
                    }
                }
            }
            bail!("stream MCP berakhir tanpa jawaban untuk id {id}");
        } else {
            let v: Value = resp.json().await.context("respons MCP bukan JSON")?;
            match self.match_response(&v, id) {
                Some(r) => r,
                None => bail!("respons MCP tidak memuat id {id}"),
            }
        }
    }

    /// Periksa satu pesan dari server. `Some(Ok/Err)` bila ini jawaban untuk id.
    fn match_response(&mut self, msg: &Value, id: i64) -> Option<Result<Value>> {
        if msg.get("id").and_then(|v| v.as_i64()) == Some(id) {
            if let Some(err) = msg.get("error") {
                return Some(Err(anyhow::anyhow!("MCP error: {err}")));
            }
            return Some(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
        }
        // Notifikasi list_changed menandai daftar perlu diambil ulang.
        if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
            if method.ends_with("/list_changed") {
                self.dirty = true;
            }
        }
        None
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});

        if let Transport::Http(_) = self.transport {
            return tokio::time::timeout(REQUEST_TIMEOUT, self.http_request(&msg, id))
                .await
                .with_context(|| format!("server MCP tidak menjawab '{method}'"))?;
        }

        self.write_stdio_message(&msg).await?;
        loop {
            let msg = tokio::time::timeout(REQUEST_TIMEOUT, self.read_stdio_message())
                .await
                .with_context(|| format!("server MCP tidak menjawab '{method}'"))??;
            let Some(msg) = msg else {
                bail!("server MCP berhenti sebelum menjawab '{method}'");
            };
            if let Some(r) = self.match_response(&msg, id) {
                return r;
            }
        }
    }

    pub async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        match &mut self.transport {
            Transport::Stdio(_) => self.write_stdio_message(&msg).await,
            Transport::Http(t) => {
                let mut req = t
                    .client
                    .post(&t.url)
                    .header("content-type", "application/json")
                    .header("mcp-protocol-version", PROTOCOL_VERSION);
                for (k, v) in &t.headers {
                    req = req.header(k, v);
                }
                if let Some(session) = &t.session {
                    req = req.header("mcp-session-id", session);
                }
                let resp = req
                    .json(&msg)
                    .send()
                    .await
                    .context("gagal mengirim notifikasi MCP")?;
                if !resp.status().is_success() {
                    bail!("server MCP HTTP menolak notifikasi: {}", resp.status());
                }
                Ok(())
            }
        }
    }

    // ── Operasi MCP ──────────────────────────────────────────────────────

    /// Panggil satu tool, kembalikan teks gabungan dari blok content.
    pub async fn call(&mut self, name: &str, arguments: Value) -> Result<String> {
        let result = self
            .request("tools/call", json!({ "name": name, "arguments": arguments }))
            .await?;

        if result.get("isError").and_then(|v| v.as_bool()).unwrap_or(false) {
            let text = extract_text(&result);
            bail!("tool MCP menolak: {text}");
        }

        let text = extract_text(&result);
        Ok(if text.is_empty() {
            "(tidak ada output)".to_string()
        } else {
            text
        })
    }

    /// Daftar resource, satu baris per item.
    pub async fn resources_list(&mut self) -> Result<String> {
        let items = self.list_all("resources/list", "resources").await?;
        if items.is_empty() {
            return Ok("tidak ada resource".to_string());
        }
        Ok(items
            .iter()
            .map(|r| {
                let uri = r.get("uri").and_then(|u| u.as_str()).unwrap_or("?");
                let name = r.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let desc = r.get("description").and_then(|d| d.as_str()).unwrap_or("");
                format!("{uri}  {name}  {desc}").trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Baca isi satu resource berdasarkan URI.
    pub async fn resource_read(&mut self, uri: &str) -> Result<String> {
        let result = self.request("resources/read", json!({"uri": uri})).await?;
        let mut out = String::new();
        if let Some(contents) = result.get("contents").and_then(|c| c.as_array()) {
            for c in contents {
                let text = c
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(String::from)
                    .unwrap_or_else(|| {
                        if c.get("blob").is_some() {
                            "[blob biner]".to_string()
                        } else {
                            String::new()
                        }
                    });
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&text);
            }
        }
        Ok(if out.is_empty() { "(resource kosong)".to_string() } else { out })
    }

    /// Daftar prompt yang disediakan server.
    pub async fn prompts_list(&mut self) -> Result<String> {
        let items = self.list_all("prompts/list", "prompts").await?;
        if items.is_empty() {
            return Ok("tidak ada prompt".to_string());
        }
        Ok(items
            .iter()
            .map(|p| {
                let name = p.get("name").and_then(|n| n.as_str()).unwrap_or("?");
                let desc = p.get("description").and_then(|d| d.as_str()).unwrap_or("");
                format!("{name}  {desc}").trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Ambil satu prompt beserta hasil ekspansinya.
    pub async fn prompt_get(&mut self, name: &str, arguments: Value) -> Result<String> {
        let result = self
            .request(
                "prompts/get",
                json!({ "name": name, "arguments": arguments }),
            )
            .await?;
        let mut out = String::new();
        if let Some(desc) = result.get("description").and_then(|d| d.as_str()) {
            if !desc.is_empty() {
                out.push_str(desc);
                out.push('\n');
            }
        }
        if let Some(messages) = result.get("messages").and_then(|m| m.as_array()) {
            for m in messages {
                let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("?");
                let text = m
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                out.push_str(&format!("[{role}] {text}\n"));
            }
        }
        Ok(out.trim_end().to_string())
    }
}

/// Kumpulan klien MCP yang hidup selama aplikasi berjalan.
#[derive(Default)]
pub struct McpManager {
    pub(crate) clients: HashMap<String, McpClient>,
    /// Konfigurasi terakhir, dipakai untuk menghubungkan ulang server.
    servers: HashMap<String, McpServerConfig>,
}

/// Ringkasan status satu klien untuk panel `/mcp`.
fn status_of(name: &str, client: &McpClient) -> crate::McpServerStatus {
    let mut detail = format!("ok · {} tool", client.tools().len());
    if client.supports_resources() {
        detail.push_str(" · res");
    }
    if client.supports_prompts() {
        detail.push_str(" · prm");
    }
    crate::McpServerStatus {
        name: name.to_string(),
        detail,
    }
}

impl McpManager {
    /// Jalankan semua server secara paralel, kembalikan status per server.
    pub async fn start_all(
        &mut self,
        servers: &HashMap<String, McpServerConfig>,
    ) -> Vec<crate::McpServerStatus> {
        self.servers = servers.clone();

        let mut set = tokio::task::JoinSet::new();
        for (name, cfg) in servers {
            let name = name.clone();
            let cfg = cfg.clone();
            set.spawn(async move {
                let res = McpClient::start(&name, &cfg).await;
                (name, res)
            });
        }

        let mut order: Vec<String> = servers.keys().cloned().collect();
        order.sort();
        let mut done: HashMap<String, crate::McpServerStatus> = HashMap::new();
        while let Some(joined) = set.join_next().await {
            let Ok((name, res)) = joined else { continue };
            let status = match res {
                Ok(client) => {
                    let status = status_of(&name, &client);
                    self.clients.insert(name.clone(), client);
                    status
                }
                Err(e) => crate::McpServerStatus {
                    name: name.clone(),
                    detail: format!("gagal: {e}"),
                },
            };
            done.insert(name, status);
        }

        order
            .into_iter()
            .filter_map(|name| done.remove(&name))
            .collect()
    }

    /// Hubungkan ulang satu server dari konfigurasi terakhir.
    /// Klien lama tetap dipakai bila percobaan baru gagal.
    pub async fn restart(&mut self, name: &str) -> Option<crate::McpServerStatus> {
        let cfg = self.servers.get(name)?.clone();
        match McpClient::start(name, &cfg).await {
            Ok(client) => {
                let status = status_of(name, &client);
                self.clients.insert(name.to_string(), client);
                Some(status)
            }
            Err(_) => None,
        }
    }
}

/// Gabungkan blok `content` bertipe text menjadi satu string.
fn extract_text(result: &Value) -> String {
    let mut out = String::new();
    if let Some(blocks) = result.get("content").and_then(|c| c.as_array()) {
        for b in blocks {
            if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|t| t.as_str()) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(t);
                }
            }
        }
    }
    out
}
