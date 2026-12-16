//! Uji transport Streamable HTTP klien MCP memakai server HTTP tiruan
//! di dalam proses (tanpa python, tanpa port tetap).

use legus_config::McpServerConfig;
use legus_runtime::mcp::McpClient;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let mut len = 0usize;
            for line in head.lines() {
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let start = pos + 4;
            while buf.len() < start + len {
                let n = sock.read(&mut tmp).await.ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = String::from_utf8_lossy(&buf[start..(start + len).min(buf.len())])
                .to_string();
            return Some((head, body));
        }
    }
}

/// Server MCP HTTP tiruan: initialize mengirim Mcp-Session-Id, lalu
/// melayani tools/list dan tools/call.
async fn spawn_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let saw_session = Arc::new(AtomicBool::new(false));
    let saw = saw_session.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let saw = saw.clone();
            tokio::spawn(async move {
                let Some((head, body)) = read_request(&mut sock).await else {
                    return;
                };
                let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
                let id = req.get("id").cloned();

                if head.to_ascii_lowercase().contains("mcp-session-id: s-1") {
                    saw.store(true, Ordering::SeqCst);
                }

                let Some(id) = id else {
                    // Notifikasi: 202 tanpa isi.
                    let _ = sock
                        .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };

                let result = match method {
                    "initialize" => json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"httpfake","version":"1"}}),
                    "tools/list" => json!({"tools":[{"name":"echo","description":"Balas teks","inputSchema":{"type":"object","properties":{"message":{"type":"string"}}}}]}),
                    "tools/call" => {
                        let msg = req.pointer("/params/arguments/message").and_then(|v| v.as_str()).unwrap_or("");
                        json!({"content":[{"type":"text","text":msg}]})
                    }
                    _ => json!(null),
                };
                let body = json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
                let extra = if method == "initialize" {
                    "Mcp-Session-Id: s-1\r\n"
                } else {
                    ""
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://{addr}/mcp"), saw_session)
}

#[tokio::test]
async fn test_mcp_http_transport_and_session() {
    let (url, saw_session) = spawn_server().await;
    let cfg = McpServerConfig {
        command: None,
        args: Vec::new(),
        env: HashMap::new(),
        url: Some(url),
        headers: HashMap::new(),
    };

    let mut client = McpClient::start("httpfake", &cfg).await.unwrap();
    let names: Vec<String> = client.tools().iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, vec!["echo".to_string()]);

    let out = client.call("echo", json!({"message": "halo http"})).await.unwrap();
    assert_eq!(out, "halo http");

    assert!(
        saw_session.load(Ordering::SeqCst),
        "klien harus mengirim Mcp-Session-Id setelah initialize"
    );
}
