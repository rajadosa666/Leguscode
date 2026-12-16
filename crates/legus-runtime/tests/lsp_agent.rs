//! Uji tool LSP lewat agent loop penuh, memakai server LSP tiruan.

use async_trait::async_trait;
use legus_config::{AppConfig, LspServerConfig};
use legus_provider::{Completion, DeltaFn, Message, Provider, ProviderRegistry, Tool, ToolCall};
use legus_runtime::{run_agent, AgentMode, PermissionMode};
use std::path::PathBuf;

struct ToolCallingProvider {
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Provider for ToolCallingProvider {
    fn name(&self) -> &str {
        "lspmock"
    }

    async fn chat_complete(
        &self,
        messages: &[Message],
        _t: &[Tool],
        _d: Option<DeltaFn<'_>>,
    ) -> anyhow::Result<Completion> {
        if let Some(m) = messages.iter().find(|m| m.role == "tool") {
            // Kembalikan output tool apa adanya supaya bisa diperiksa.
            return Ok(Completion {
                text: Some(m.content.clone()),
                tool_calls: None,
                usage: None,
            });
        }
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Completion {
            text: None,
            tool_calls: Some(vec![ToolCall {
                id: "d1".to_string(),
                name: "definition".to_string(),
                arguments: serde_json::json!({
                    "path": "lsp_agent_test.rs",
                    "line": 2,
                    "column": 9
                }),
            }]),
            usage: None,
        })
    }
}

#[tokio::test]
async fn test_definition_tool_through_agent_loop() {
    let path = PathBuf::from("lsp_agent_test.rs");
    std::fs::write(&path, "fn main() {\n    let x = 1;\n}\n").unwrap();

    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
    let mut lsp = std::collections::HashMap::new();
    lsp.insert(
        "rust".to_string(),
        LspServerConfig {
            command: "python3".to_string(),
            args: vec![script.to_string_lossy().to_string()],
        },
    );

    let config = AppConfig {
        providers: std::collections::HashMap::new(),
        default_provider: None,
        max_iterations: None,
        max_context_tokens: None,
        compact_at_percent: None,
        lsp,
    };

    let registry = ProviderRegistry::from_providers(vec![Box::new(ToolCallingProvider {
        calls: std::sync::atomic::AtomicUsize::new(0),
    })]);
    let tools = legus_runtime::default_tool_registry();

    let (text, _all, _usage) = run_agent(
        "cari definisi",
        Some("lspmock"),
        &registry,
        &config,
        Vec::new(),
        &tools,
        None,
        PermissionMode::Breeze,
        AgentMode::Build,
        &std::collections::HashMap::new(),
        0,
    )
    .await
    .unwrap();

    assert!(
        text.contains(":3:5"),
        "output tool harus memuat lokasi definisi: {text}"
    );

    let _ = std::fs::remove_file(&path);
}
