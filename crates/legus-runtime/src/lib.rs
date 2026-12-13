use anyhow::{Context, Result};
use legus_config::AppConfig;
use legus_provider::{Message, Provider, ProviderRegistry, Tool};
use legus_tools::ToolRegistry;
use tokio::sync::mpsc;

/// Batas maksimum iterasi agent loop untuk mencegah loop tak terbatas.
const MAX_ITERATIONS: usize = 10;

/// Event yang dikirim ke TUI selama agent berjalan.
pub enum UiEvent {
    /// Teks bagian-bagian yang akan ditambahkan ke pesan asisten (streaming).
    AssistantText(String),
    /// Perbarui status bar (misal: "thinking...", "ready").
    Status(String),
    /// Agent selesai.
    Done,
}

/// Eksekusi agent loop dengan streaming events via channel.
pub async fn run_agent(
    prompt: &str,
    provider_name: Option<&str>,
    registry: &ProviderRegistry,
    config: &AppConfig,
    messages: Vec<Message>,
    tool_registry: &ToolRegistry,
    tx: Option<mpsc::UnboundedSender<UiEvent>>,
) -> Result<(String, Vec<Message>)> {
    let provider = provider_name
        .and_then(|n| registry.get(n))
        .or_else(|| registry.default(config))
        .context("Tidak ada provider yang tersedia")?;

    let mut all_messages = messages;
    all_messages.push(Message::user(prompt));

    let tools: Vec<Tool> = tool_registry
        .list()
        .into_iter()
        .map(|td| Tool { name: td.name, description: td.description, parameters: td.parameters })
        .collect();

    for _iteration in 0..MAX_ITERATIONS {
        if let Some(ref tx) = tx {
            let _ = tx.send(UiEvent::Status("thinking...".to_string()));
        }

        let completion = provider.chat_complete(&all_messages, &tools).await?;

        // Jika ada teks tanpa tool call, selesaikan dengan streaming
        if let Some(text) = &completion.text {
            if completion.tool_calls.is_none() {
                all_messages.push(Message::assistant(text));
                if let Some(ref tx) = tx {
                    // Kirim teks dalam potongan kecil untuk efek mengetik
                    let mut sent = 0;
                    let chunk = 8;
                    while sent < text.len() {
                        let end = (sent + chunk).min(text.len());
                        let piece = &text[sent..end];
                        let _ = tx.send(UiEvent::AssistantText(piece.to_string()));
                        sent = end;
                        tokio::time::sleep(tokio::time::Duration::from_millis(15)).await;
                    }
                    let _ = tx.send(UiEvent::Done);
                }
                return Ok((text.clone(), all_messages));
            }
        }

        // Jika ada tool call, eksekusi dan lanjutkan loop
        if let Some(tool_calls) = &completion.tool_calls {
            if let Some(text) = &completion.text {
                if !text.is_empty() {
                    all_messages.push(Message::assistant(text));
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::AssistantText(text.clone()));
                    }
                }
            }

            for tool_call in tool_calls {
                let result = tool_registry.execute(&tool_call.name, tool_call.arguments.clone());
                let result_str = match result {
                    Ok(r) => r.output,
                    Err(e) => format!("Error: {e}"),
                };

                let tool_msg = format!("[{}] {}", tool_call.id, result_str);
                all_messages.push(Message::tool(&tool_call.id, &result_str));

                if let Some(ref tx) = tx {
                    let _ = tx.send(UiEvent::AssistantText(format!(
                        "\n[Tool: {}]\n{}\n",
                        tool_call.name, result_str
                    )));
                }
            }

            all_messages.push(Message::assistant(""));
            continue;
        }

        break;
    }

    Err(anyhow::anyhow!(
        "Agent loop mencapai batas maksimum {} iterasi tanpa teks final",
        MAX_ITERATIONS
    ))
}

/// Inisialisasi ToolRegistry dengan default tools.
pub fn default_tool_registry() -> ToolRegistry {
    legus_tools::default_tools()
}
