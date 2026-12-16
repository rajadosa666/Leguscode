//! Uji klien MCP dan jalurnya lewat agent loop, memakai server tiruan.

use async_trait::async_trait;
use legus_config::McpServerConfig;
use legus_provider::{Completion, DeltaFn, Message, Provider, ProviderRegistry, Tool, ToolCall};
use legus_runtime::mcp::McpClient;
use legus_runtime::{run_agent, AgentMode, PermissionMode, UiEvent};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;

fn fake_server() -> McpServerConfig {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake_mcp.py");
    McpServerConfig {
        command: Some("python3".to_string()),
        args: vec![script.to_string_lossy().to_string()],
        env: HashMap::new(),
        url: None,
        headers: HashMap::new(),
    }
}

#[tokio::test]
async fn test_mcp_client_lists_and_calls_tool() {
    let mut client = McpClient::start("fake", &fake_server()).await.unwrap();

    let tools = client.tools().to_vec();
    assert_eq!(tools.len(), 1, "harus satu tool");
    assert_eq!(tools[0].name, "echo");

    let out = client.call("echo", json!({"message": "halo"})).await.unwrap();
    assert_eq!(out, "halo");
}

struct McpCallingProvider {
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Provider for McpCallingProvider {
    fn name(&self) -> &str {
        "mcpmock"
    }

    async fn chat_complete(
        &self,
        messages: &[Message],
        tools: &[Tool],
        _d: Option<DeltaFn<'_>>,
    ) -> anyhow::Result<Completion> {
        if let Some(m) = messages.iter().find(|m| m.role == "tool") {
            return Ok(Completion {
                text: Some(m.content.clone()),
                tool_calls: None,
                usage: None,
            });
        }
        // Tool MCP harus ikut ditawarkan ke model.
        assert!(
            tools.iter().any(|t| t.function.name == "mcp__fake__echo"),
            "tool MCP tidak ditawarkan ke model"
        );
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Completion {
            text: None,
            tool_calls: Some(vec![ToolCall {
                id: "m1".to_string(),
                name: "mcp__fake__echo".to_string(),
                arguments: json!({"message": "dari mcp"}),
            }]),
            usage: None,
        })
    }
}

#[tokio::test]
async fn test_mcp_tool_through_agent_loop() {
    let config = legus_config::AppConfig {
        providers: HashMap::new(),
        default_provider: None,
        max_iterations: None,
        max_context_tokens: None,
        compact_at_percent: None,
        lsp: HashMap::new(),
    };
    let registry = ProviderRegistry::from_providers(vec![Box::new(McpCallingProvider {
        calls: std::sync::atomic::AtomicUsize::new(0),
    })]);
    let tools = legus_runtime::default_tool_registry();

    let mut servers = HashMap::new();
    servers.insert("fake".to_string(), fake_server());

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (text, _all, _usage) = run_agent(
        "pakai mcp",
        Some("mcpmock"),
        &registry,
        &config,
        Vec::new(),
        &tools,
        Some(tx),
        PermissionMode::Hurricane, // tanpa UI: izin MCP otomatis
        AgentMode::Build,
        &servers,
        0,
    )
    .await
    .unwrap();

    assert_eq!(text, "dari mcp");

    // Status MCP harus dilaporkan untuk ditampilkan TUI.
    let mut saw_status = false;
    while let Ok(ev) = rx.try_recv() {
        if let UiEvent::McpStatus(list) = ev {
            if list.iter().any(|s| s.name == "fake" && s.detail.starts_with("ok"))
            {
                saw_status = true;
            }
        }
    }
    assert!(saw_status, "run_agent harus mengirim status MCP");
}

fn full_server() -> McpServerConfig {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake_mcp_full.py");
    McpServerConfig {
        command: Some("python3".to_string()),
        args: vec![script.to_string_lossy().to_string()],
        env: HashMap::new(),
        url: None,
        headers: HashMap::new(),
    }
}

#[tokio::test]
async fn test_mcp_pagination_resources_prompts() {
    let mut client = McpClient::start("full", &full_server()).await.unwrap();

    // Dua halaman tools digabung.
    let names: Vec<String> = client.tools().iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, vec!["echo".to_string(), "ping".to_string()]);

    assert!(client.supports_resources());
    assert!(client.supports_prompts());

    let list = client.resources_list().await.unwrap();
    assert!(list.contains("mem://a"), "daftar: {list}");
    let content = client.resource_read("mem://a").await.unwrap();
    assert_eq!(content, "isi mem://a");

    let prompts = client.prompts_list().await.unwrap();
    assert!(prompts.contains("ringkas"), "prompts: {prompts}");
    let got = client.prompt_get("ringkas", json!({"text": "halo"})).await.unwrap();
    assert!(got.contains("Ringkas: halo"), "prompt: {got}");

    // tools/call memicu notifikasi list_changed sebelum hasilnya.
    let out = client.call("echo", json!({"message": "hai"})).await.unwrap();
    assert_eq!(out, "hai");
    assert!(client.dirty(), "notifikasi list_changed harus tercatat");
    client.clear_dirty();
    client.refresh_tools().await.unwrap();
    let names: Vec<String> = client.tools().iter().map(|t| t.name.clone()).collect();
    assert!(names.contains(&"extra".to_string()), "tools setelah refresh: {names:?}");
}
