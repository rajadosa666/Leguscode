//! Klien MCP minimal: JSON-RPC 2.0 lewat stdio dengan framing Content-Length.
//!
//! Hanya yang dipakai: initialize, notifications/initialized, tools/list,
//! dan tools/call.

use anyhow::{bail, Context, Result};
use legus_config::McpServerConfig;
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Batas waktu satu permintaan MCP.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Satu tool yang diiklankan server.
#[derive(Debug, Clone)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    tools: Vec<McpTool>,
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl McpClient {
    /// Jalankan server, handshake, lalu ambil daftar tool.
    pub async fn start(name: &str, cfg: &McpServerConfig) -> Result<Self> {
        let mut cmd = Command::new(&cfg.command);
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
        let stdout = BufReader::new(child.stdout.take().context("stdout server MCP tidak tersedia")?);

        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
            tools: Vec::new(),
        };

        client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "legus", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await
            .with_context(|| format!("server MCP '{name}' gagal initialize"))?;

        client.notify("notifications/initialized", json!({})).await?;

        let listed = client.request("tools/list", json!({})).await?;
        client.tools = listed
            .get("tools")
            .and_then(|t| t.as_array())
            .map(|arr| {
                arr.iter()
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
                                .unwrap_or_else(|| json!({"type":"object"})),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(client)
    }

    pub fn tools(&self) -> &[McpTool] {
        &self.tools
    }

    async fn write_message(&mut self, value: &Value) -> Result<()> {
        let body = serde_json::to_vec(value)?;
        self.stdin
            .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
            .await?;
        self.stdin.write_all(&body).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn read_message(&mut self) -> Result<Option<Value>> {
        let mut length: usize = 0;
        loop {
            let mut line = String::new();
            if self.stdout.read_line(&mut line).await? == 0 {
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

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.write_message(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;

        loop {
            let msg = tokio::time::timeout(REQUEST_TIMEOUT, self.read_message())
                .await
                .with_context(|| format!("server MCP tidak menjawab '{method}'"))??;
            let Some(msg) = msg else {
                bail!("server MCP berhenti sebelum menjawab '{method}'");
            };
            if msg.get("id").and_then(|v| v.as_i64()) == Some(id) {
                if let Some(err) = msg.get("error") {
                    bail!("MCP error pada '{method}': {err}");
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            // Notifikasi/log dari server diabaikan pada klien minimal ini.
        }
    }

    pub async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.write_message(&json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await
    }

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
