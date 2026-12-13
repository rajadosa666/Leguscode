use anyhow::{Context, Result};
use legus_config::AppConfig;
use legus_provider::{Message, ProviderRegistry, Tool, ToolFunction};
use legus_tools::ToolRegistry;
use tokio::sync::mpsc;

/// Batas maksimum iterasi agent loop untuk mencegah loop tak terbatas.
const MAX_ITERATIONS: usize = 10;

/// Jumlah maksimum pesan yang dipertahankan dalam riwayat percakapan.
/// Pesan lebih lama akan dipotong untuk mencegah overflow context window.
const MAX_MESSAGES: usize = 20;

/// Instruksi dasar agar model bertindak sebagai agent coding, bukan chatbot.
const SYSTEM_PROMPT: &str = "Kamu adalah Legus, agent coding di terminal. \
Gunakan tool yang tersedia untuk membaca, menulis, mengedit, dan mencari berkas \
sebelum menjawab pertanyaan tentang isi repositori. Jangan mengarang isi berkas: \
baca dulu dengan tool. Path selalu relatif terhadap direktori kerja. \
Jawab ringkas dalam bahasa yang dipakai pengguna.";

/// Event yang dikirim ke TUI selama agent berjalan.
pub enum UiEvent {
    /// Teks bagian-bagian yang akan ditambahkan ke pesan asisten (streaming).
    AssistantText(String),
    /// Perbarui status bar (misal: "thinking...", "ready").
    Status(String),
    /// Pesan baru dari agent (dikirim saat selesai).
    Messages(Vec<Message>),
    /// Error dari agent (dikirim saat gagal).
    Error(String),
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
    if !all_messages.iter().any(|m| m.role == "system") {
        all_messages.insert(0, Message::system(SYSTEM_PROMPT));
    }
    all_messages.push(Message::user(prompt));

    let tools: Vec<Tool> = tool_registry
            .list()
            .into_iter()
            .map(|td| Tool {
                r#type: "function".to_string(),
                function: ToolFunction {
                    name: td.name,
                    description: td.description,
                    parameters: td.parameters,
                },
            })
            .collect();

    for _iteration in 0..MAX_ITERATIONS {
        if let Some(ref tx) = tx {
            let _ = tx.send(UiEvent::Status("thinking...".to_string()));
        }

        // Potong riwayat pesan agar tidak melebihi batas context window
        if all_messages.len() > MAX_MESSAGES {
            // Simpan pesan sistem di awal, ambil pesan terbaru dari sisa
            let system_messages: Vec<Message> = all_messages
                .iter()
                .filter(|m| m.role == "system")
                .cloned()
                .collect();
            let other_messages: Vec<Message> = all_messages
                .iter()
                .filter(|m| m.role != "system")
                .cloned()
                .collect();
            let keep = MAX_MESSAGES.saturating_sub(system_messages.len());
            let trimmed: Vec<Message> = other_messages
                .into_iter()
                .rev()
                .take(keep)
                .rev()
                .collect();
            all_messages = system_messages.into_iter().chain(trimmed).collect();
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
                    let _ = tx.send(UiEvent::Messages(all_messages.clone()));
                }
                return Ok((text.clone(), all_messages));
            }
        }

        // Jika ada tool call, eksekusi dan lanjutkan loop
        if let Some(tool_calls) = &completion.tool_calls {
            // Pesan assistant harus membawa tool_calls agar provider dapat
            // mencocokkan hasil tool pada iterasi berikutnya.
            let mut assistant_msg = Message::assistant(
                completion.text.as_deref().unwrap_or_default(),
            );
            assistant_msg.tool_calls = Some(tool_calls.clone());
            all_messages.push(assistant_msg);

            if let Some(text) = &completion.text {
                if !text.is_empty() {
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

                all_messages.push(Message::tool(&tool_call.id, &result_str));

                if let Some(ref tx) = tx {
                    let _ = tx.send(UiEvent::AssistantText(format!(
                        "\n[Tool: {}]\n{}\n",
                        tool_call.name, result_str
                    )));
                }
            }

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
