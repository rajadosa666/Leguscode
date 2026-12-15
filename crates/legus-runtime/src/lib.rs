use anyhow::{Context, Result};
use legus_config::AppConfig;
use legus_provider::{DeltaFn, Message, ProviderRegistry, Tool, ToolFunction, Usage};
use legus_tools::ToolRegistry;
use tokio::sync::mpsc;

/// Jumlah maksimum pesan yang dipertahankan dalam riwayat percakapan.
/// Pesan lebih lama akan dipotong untuk mencegah overflow context window.
const MAX_MESSAGES: usize = 20;

/// Instruksi dasar agar model bertindak sebagai agent coding, bukan chatbot.
const SYSTEM_PROMPT: &str = "Kamu adalah Legus, agent coding di terminal. \
Gunakan tool yang tersedia untuk membaca, menulis, mengedit, dan mencari berkas \
sebelum menjawab pertanyaan tentang isi repositori. Jangan mengarang isi berkas: \
baca dulu dengan tool. Path selalu relatif terhadap direktori kerja. \
Jawab ringkas dalam bahasa yang dipakai pengguna.";

/// Keterangan platform agar model memakai perintah shell yang benar.
fn platform_hint() -> String {
    let (shell, _) = legus_tools::shell_command();
    let sep = if cfg!(target_os = "windows") { "\\" } else { "/" };
    format!(
        "\n\nPlatform: {} (pemisah path '{}', shell '{}'). \
Pakai perintah yang sesuai platform ini saat memanggil tool bash.",
        std::env::consts::OS,
        sep,
        shell
    )
}

/// Perilaku agent. Plan hanya membaca, build boleh mengubah.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMode {
    Plan,
    Build,
}

impl AgentMode {
    /// Tool yang diizinkan pada mode ini.
    pub fn allows(&self, tool: &str) -> bool {
        match self {
            AgentMode::Build => true,
            AgentMode::Plan => matches!(tool, "read" | "ls" | "grep" | "glob" | "git"),
        }
    }
}

/// Preset izin. Membungkus dua knop: approval dan batas folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    /// Tanya semua; path terbatas di folder kerja.
    Breeze,
    /// Tulis/edit langsung; shell tetap tanya; path terbatas.
    Gale,
    /// Tanpa tanya; path boleh keluar folder.
    Hurricane,
}

impl PermissionMode {
    pub fn name(&self) -> &'static str {
        match self {
            PermissionMode::Breeze => "breeze",
            PermissionMode::Gale => "gale",
            PermissionMode::Hurricane => "hurricane",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "breeze" => Some(PermissionMode::Breeze),
            "gale" => Some(PermissionMode::Gale),
            "hurricane" => Some(PermissionMode::Hurricane),
            _ => None,
        }
    }

    /// Apakah `write`/`edit` perlu konfirmasi.
    pub fn asks_write(&self) -> bool {
        matches!(self, PermissionMode::Breeze)
    }

    /// Apakah `bash` perlu konfirmasi.
    pub fn asks_shell(&self) -> bool {
        !matches!(self, PermissionMode::Hurricane)
    }

    /// Apakah tool berkas boleh menyentuh path di luar folder kerja.
    pub fn free_paths(&self) -> bool {
        matches!(self, PermissionMode::Hurricane)
    }
}

/// Event yang dikirim ke TUI selama agent berjalan.
pub enum UiEvent {
    /// Potongan teks asisten (streaming).
    AssistantText(String),
    /// Perbarui status bar (misal: "thinking...", "ready").
    Status(String),
    /// Pesan baru dari agent (dikirim saat selesai).
    Messages(Vec<Message>),
    /// Error dari agent (dikirim saat gagal).
    Error(String),
    /// Pemakaian token kumulatif sejauh ini.
    Usage(Usage),
    /// Hasil pengambilan daftar model dari provider.
    Models(Result<Vec<String>, String>),
    /// Minta izin menjalankan perintah shell. TUI membalas lewat `reply`.
    Permission {
        command: String,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
}

/// Ganti sebutan `@path` dengan isi berkas agar model tidak perlu membacanya
/// lewat tool. Path absolut dan `..` diabaikan.
fn expand_mentions(prompt: &str) -> String {
    let mut extra = String::new();
    for word in prompt.split_whitespace() {
        let Some(rel) = word.strip_prefix('@') else { continue };
        let rel = rel.trim_end_matches(['.', ',', ';', ':', ')']);
        // Tolak path absolut (termasuk C:\ di Windows) dan traversal.
        let path = std::path::Path::new(rel);
        if rel.is_empty()
            || path.is_absolute()
            || path.has_root()
            || path.components().any(|c| c.as_os_str() == "..")
        {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(rel) {
            let limited: String = content.chars().take(4000).collect();
            extra.push_str(&format!("\n\n--- isi {rel} ---\n{limited}"));
        }
    }
    if extra.is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}{extra}")
    }
}

/// Susun system prompt: instruksi dasar ditambah aturan proyek dari AGENTS.md.
fn system_prompt() -> String {
    let mut prompt = SYSTEM_PROMPT.to_string();
    prompt.push_str(&platform_hint());
    for name in ["AGENTS.md", "AGENT.md"] {
        if let Ok(extra) = std::fs::read_to_string(name) {
            let extra = extra.trim();
            if !extra.is_empty() {
                prompt.push_str("\n\n=== ATURAN PROYEK (");
                prompt.push_str(name);
                prompt.push_str(") ===\n");
                // Batasi agar tidak membanjiri context window.
                let limited: String = extra.chars().take(4000).collect();
                prompt.push_str(&limited);
                break;
            }
        }
    }
    prompt
}

/// Eksekusi agent loop dengan streaming events via channel.
///
/// `perms` menentukan kapan perlu konfirmasi dan apakah tool berkas boleh
/// keluar dari direktori kerja. Di TUI, izin ditanyakan lewat channel sehingga nilai ini
/// hanya dipakai saat tidak ada UI.
pub async fn run_agent(
    prompt: &str,
    provider_name: Option<&str>,
    registry: &ProviderRegistry,
    config: &AppConfig,
    messages: Vec<Message>,
    tool_registry: &ToolRegistry,
    tx: Option<mpsc::UnboundedSender<UiEvent>>,
    perms: PermissionMode,
    mode: AgentMode,
    depth: usize,
) -> Result<(String, Vec<Message>, Usage)> {
    let provider = provider_name
        .and_then(|n| registry.get(n))
        .or_else(|| registry.default(config))
        .context("Tidak ada provider yang tersedia")?;

    let mut all_messages = messages;
    if !all_messages.iter().any(|m| m.role == "system") {
        let mut prompt = system_prompt();
        if mode == AgentMode::Plan {
            prompt.push_str(
                "\n\nMode plan aktif: hanya membaca. Jangan mengubah berkas, \
jangan menjalankan perintah shell. Rancang langkah lalu jelaskan rencananya.",
            );
        }
        all_messages.insert(0, Message::system(&prompt));
    }
    all_messages.push(Message::user(&expand_mentions(prompt)));

    let tools: Vec<Tool> = tool_registry
        .list()
        .into_iter()
        // Subagent tidak boleh memanggil subagent lain.
        .filter(|td| mode.allows(&td.name) && !(depth > 0 && td.name == "task"))
        .map(|td| Tool {
            r#type: "function".to_string(),
            function: ToolFunction {
                name: td.name,
                description: td.description,
                parameters: td.parameters,
            },
        })
        .collect();

    // Callback streaming yang meneruskan delta teks ke TUI bila ada.
    let delta_cb = |s: String| {
        if let Some(ref t) = tx {
            let _ = t.send(UiEvent::AssistantText(s));
        }
    };

    let max_iterations = config.max_iterations();
    let provider_label = provider.name().to_string();
    let mut total_usage = Usage::default();

    for _ in 0..max_iterations {
        if let Some(ref tx) = tx {
            let _ = tx.send(UiEvent::Status("thinking...".to_string()));
        }

        // Potong riwayat pesan agar tidak melebihi batas context window.
        if all_messages.len() > MAX_MESSAGES {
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
            let mut trimmed: Vec<Message> =
                other_messages.into_iter().rev().take(keep).rev().collect();
            // Hasil tool tanpa pemanggil di depannya ditolak provider, jadi
            // buang yang berada di awal jendela setelah pemotongan.
            while trimmed.first().map(|m| m.role == "tool").unwrap_or(false) {
                trimmed.remove(0);
            }
            all_messages = system_messages.into_iter().chain(trimmed).collect();
        }

        let on_delta: Option<DeltaFn<'_>> = if tx.is_some() {
            Some(&delta_cb)
        } else {
            None
        };

        let completion = provider
            .chat_complete(&all_messages, &tools, on_delta)
            .await?;

        // Akumulasi pemakaian token beserta perkiraan biaya.
        if let Some(u) = completion.usage {
            let mut u = u;
            if let Some(pc) = config.provider(&provider_label) {
                u.cost_usd = u.prompt_tokens as f64 / 1_000_000.0 * pc.price_in.unwrap_or(0.0)
                    + u.completion_tokens as f64 / 1_000_000.0 * pc.price_out.unwrap_or(0.0);
            }
            total_usage.add(&u);
            if let Some(ref tx) = tx {
                let _ = tx.send(UiEvent::Usage(total_usage));
            }
        }

        // Ada tool call: simpan pesan assistant, eksekusi tool, ulangi.
        if let Some(tool_calls) = &completion.tool_calls {
            let mut assistant_msg =
                Message::assistant(completion.text.as_deref().unwrap_or_default());
            assistant_msg.tool_calls = Some(tool_calls.clone());
            all_messages.push(assistant_msg);

            for tool_call in tool_calls {
                // Subagent dijalankan langsung oleh runtime, bukan registry.
                if tool_call.name == "task" {
                    let description = tool_call
                        .arguments
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tugas");
                    let sub_prompt = tool_call
                        .arguments
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");

                    if depth > 0 {
                        let msg = "Subagent tidak boleh memanggil task lagi.";
                        all_messages.push(Message::tool(&tool_call.id, msg));
                        continue;
                    }

                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::Status(format!("subagent: {description}")));
                    }

                    let nested = Box::pin(run_agent(
                        sub_prompt,
                        Some(provider.name()),
                        registry,
                        config,
                        Vec::new(),
                        tool_registry,
                        None,
                        PermissionMode::Breeze,
                        AgentMode::Plan,
                        depth + 1,
                    ))
                    .await;

                    let result_str = match nested {
                        Ok((text, _, _)) => text,
                        Err(e) => format!("Subagent gagal: {e}"),
                    };
                    all_messages.push(Message::tool(&tool_call.id, &result_str));
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::AssistantText(format!(
                            "\n[Subagent: {description}]\n{}\n",
                            ringkas(&result_str, 400)
                        )));
                        let _ = tx.send(UiEvent::Status("thinking…".to_string()));
                    } else {
                        eprintln!("[Subagent: {description}]\n{}", ringkas(&result_str, 400));
                    }
                    continue;
                }

                // Mode plan menolak tool yang mengubah berkas.
                if !mode.allows(&tool_call.name) {
                    let msg = format!(
                        "Mode plan: tool '{}' tidak diizinkan. Tekan tab untuk pindah ke mode build.",
                        tool_call.name
                    );
                    all_messages.push(Message::tool(&tool_call.id, &msg));
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::AssistantText(format!(
                            "\n[Tool: {}]\n{}\n",
                            tool_call.name, msg
                        )));
                    } else {
                        eprintln!("[Tool: {}]\n{}\n", tool_call.name, msg);
                    }
                    continue;
                }

                // Gerbang izin mengikuti preset: breeze/gale/hurricane.
                let needs_ask = match tool_call.name.as_str() {
                    "bash" => perms.asks_shell(),
                    "write" | "edit" => perms.asks_write(),
                    _ => false,
                };

                let denied: Option<String> = if needs_ask {
                    let command = if tool_call.name == "bash" {
                        tool_call
                            .arguments
                            .get("command")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string()
                    } else {
                        format!(
                            "{} {}",
                            tool_call.name,
                            tool_call
                                .arguments
                                .get("path")
                                .and_then(|v| v.as_str())
                                .unwrap_or("(tanpa path)")
                        )
                    };

                    match tx {
                        Some(ref tx) => {
                            let (otx, orx) = tokio::sync::oneshot::channel();
                            let _ = tx.send(UiEvent::Permission {
                                command: command.clone(),
                                reply: otx,
                            });
                            if orx.await.unwrap_or(false) {
                                None
                            } else {
                                Some("Ditolak pengguna.".to_string())
                            }
                        }
                        // Tanpa UI tidak ada yang bisa dimintai izin. Shell
                        // ditolak kecuali preset hurricane; tulis/edit boleh
                        // karena pengguna menjalankan mode non-interaktif.
                        None => {
                            if tool_call.name == "bash" && perms != PermissionMode::Hurricane {
                                Some(
                                    "Ditolak: shell butuh izin. Jalankan dengan --permissions hurricane."
                                        .to_string(),
                                )
                            } else {
                                None
                            }
                        }
                    }
                } else {
                    None
                };

                let result = match denied {
                    Some(msg) => Ok(legus_tools::ToolResult {
                        success: false,
                        output: msg,
                    }),
                    None => tool_registry.execute(
                        &tool_call.name,
                        tool_call.arguments.clone(),
                        perms.free_paths(),
                    ),
                };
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
                } else {
                    // CLI: tampilkan aktivitas tool (termasuk diff) ke stderr.
                    eprintln!("[Tool: {}]\n{}\n", tool_call.name, result_str);
                }
            }

            continue;
        }

        // Tidak ada tool call: ini jawaban final.
        if let Some(text) = &completion.text {
            all_messages.push(Message::assistant(text));
            return Ok((text.clone(), all_messages, total_usage));
        }

        break;
    }

    Err(anyhow::anyhow!(
        "Agent loop mencapai batas maksimum {} iterasi tanpa teks final",
        max_iterations
    ))
}

/// Potong teks panjang untuk ditampilkan di transkrip.
fn ringkas(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}…")
}

/// Inisialisasi ToolRegistry dengan default tools.
pub fn default_tool_registry() -> ToolRegistry {
    legus_tools::default_tools()
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use legus_provider::{Completion, Provider, ToolCall};
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Provider palsu: meminta satu tool call pada panggilan pertama,
    /// lalu mengembalikan teks final. Mencatat berapa kali dipanggil.
    struct MockProvider {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn name(&self) -> &str {
            "mock"
        }

        async fn chat_complete(
            &self,
            messages: &[Message],
            _tools: &[Tool],
            on_delta: Option<DeltaFn<'_>>,
        ) -> Result<Completion> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return Ok(Completion {
                    text: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "call_1".to_string(),
                        name: "ls".to_string(),
                        arguments: serde_json::json!({ "path": "." }),
                    }]),
                    usage: None,
                });
            }
            // Panggilan kedua harus membawa hasil tool dari panggilan pertama.
            assert!(
                messages.iter().any(|m| m.role == "tool"),
                "pesan tool harus ada sebelum jawaban final"
            );
            let text = "selesai".to_string();
            if let Some(cb) = on_delta {
                cb(text.clone());
            }
            Ok(Completion {
                text: Some(text),
                tool_calls: None,
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn test_agent_loop_executes_tool_then_returns_text() {
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = ProviderRegistry::from_providers(vec![Box::new(MockProvider {
            calls: calls.clone(),
        })]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
        };
        let tools = default_tool_registry();

        let (text, all, _usage) = run_agent(
            "apa isi direktori?",
            Some("mock"),
            &registry,
            &config,
            Vec::new(),
            &tools,
            None,
            PermissionMode::Breeze,
            AgentMode::Build,
            0,
        )
        .await
        .unwrap();

        assert_eq!(text, "selesai");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(all.iter().any(|m| m.role == "system"));
        assert!(all.iter().any(|m| m.role == "tool"));
        // Pesan assistant pemanggil tool harus menyimpan tool_calls.
        assert!(all
            .iter()
            .any(|m| m.role == "assistant" && m.tool_calls.is_some()));
    }

    #[test]
    fn test_system_prompt_includes_agents_md() {
        // Ditulis di direktori kerja saat test; dibersihkan setelahnya.
        let path = "AGENTS.md";
        let existed = std::path::Path::new(path).exists();
        if !existed {
            std::fs::write(path, "Selalu pakai bahasa Indonesia.").unwrap();
        }
        let prompt = system_prompt();
        if !existed {
            let _ = std::fs::remove_file(path);
        }
        assert!(prompt.contains("Legus"));
        assert!(prompt.contains("ATURAN PROYEK"));
        assert!(prompt.contains("bahasa Indonesia"));
    }

    /// Provider yang meminta tool bash sekali, lalu menjawab.
    struct BashProvider;

    #[async_trait]
    impl Provider for BashProvider {
        fn name(&self) -> &str {
            "bashmock"
        }
        async fn chat_complete(
            &self,
            messages: &[Message],
            _t: &[Tool],
            _d: Option<DeltaFn<'_>>,
        ) -> Result<Completion> {
            if let Some(m) = messages.iter().find(|m| m.role == "tool") {
                return Ok(Completion {
                    text: Some(m.content.clone()),
                    tool_calls: None,
                    usage: None,
                });
            }
            Ok(Completion {
                text: None,
                tool_calls: Some(vec![ToolCall {
                    id: "b1".to_string(),
                    name: "bash".to_string(),
                    arguments: serde_json::json!({ "command": "echo dijalankan" }),
                }]),
                usage: None,
            })
        }
    }

    #[test]
    fn test_system_prompt_mentions_platform() {
        let p = system_prompt();
        assert!(p.contains("Platform:"));
        assert!(p.contains(std::env::consts::OS));
        if cfg!(target_os = "windows") {
            assert!(p.contains("cmd"));
        } else {
            assert!(p.contains("sh"));
        }
    }

    #[test]
    fn test_expand_mentions_inlines_file() {
        let path = "mention_test.txt";
        std::fs::write(path, "ISI-RAHASIA").unwrap();
        let out = expand_mentions(&format!("ringkas @{path}"));
        let _ = std::fs::remove_file(path);
        assert!(out.contains("ISI-RAHASIA"));
        assert!(out.contains("isi mention_test.txt"));
    }

    #[test]
    fn test_expand_mentions_ignores_missing_and_unsafe() {
        let out = expand_mentions("lihat @/etc/passwd dan @../secret dan @tidak_ada.txt");
        assert!(!out.contains("--- isi"));
    }

    #[test]
    fn test_expand_mentions_rejects_absolute_paths() {
        for bad in ["@/etc/passwd", "@C:\\Windows\\win.ini", "@..\\rahasia.txt"] {
            let out = expand_mentions(bad);
            assert!(!out.contains("--- isi"), "harus ditolak: {bad}");
        }
    }

    /// Subagent: permintaan pertama meminta tool `task`, panggilan berikutnya
    /// mengembalikan teks hasil.
    struct TaskProvider;

    #[async_trait]
    impl Provider for TaskProvider {
        fn name(&self) -> &str {
            "taskmock"
        }
        async fn chat_complete(
            &self,
            messages: &[Message],
            tools: &[Tool],
            _d: Option<DeltaFn<'_>>,
        ) -> Result<Completion> {
            let subagent = messages.iter().any(|m| m.role == "user" && m.content == "riset");
            if subagent {
                // Subagent tidak boleh ditawari tool task.
                assert!(
                    !tools.iter().any(|t| t.function.name == "task"),
                    "tool task tidak boleh ada di subagent"
                );
                return Ok(Completion {
                    text: Some("hasil riset".to_string()),
                    tool_calls: None,
                    usage: None,
                });
            }
            if let Some(m) = messages.iter().find(|m| m.role == "tool") {
                return Ok(Completion {
                    text: Some(m.content.clone()),
                    tool_calls: None,
                    usage: None,
                });
            }
            Ok(Completion {
                text: None,
                tool_calls: Some(vec![ToolCall {
                    id: "t1".to_string(),
                    name: "task".to_string(),
                    arguments: serde_json::json!({
                        "description": "riset",
                        "prompt": "riset"
                    }),
                }]),
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn test_subagent_returns_result_to_parent() {
        let registry = ProviderRegistry::from_providers(vec![Box::new(TaskProvider)]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
        };
        let tools = default_tool_registry();
        let (text, all, _) = run_agent(
            "kerjakan",
            Some("taskmock"),
            &registry,
            &config,
            Vec::new(),
            &tools,
            None,
            PermissionMode::Breeze,
            AgentMode::Build,
            0,
        )
        .await
        .unwrap();

        assert_eq!(text, "hasil riset");
        assert!(all.iter().any(|m| m.role == "tool" && m.content.contains("hasil riset")));
    }

    #[tokio::test]
    async fn test_plan_mode_rejects_write() {
        struct WriteProvider;
        #[async_trait]
        impl Provider for WriteProvider {
            fn name(&self) -> &str {
                "writemock"
            }
            async fn chat_complete(
                &self,
                messages: &[Message],
                _t: &[Tool],
                _d: Option<DeltaFn<'_>>,
            ) -> Result<Completion> {
                if let Some(m) = messages.iter().find(|m| m.role == "tool") {
                    return Ok(Completion {
                        text: Some(m.content.clone()),
                        tool_calls: None,
                        usage: None,
                    });
                }
                Ok(Completion {
                    text: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "w1".to_string(),
                        name: "write".to_string(),
                        arguments: serde_json::json!({"path": "x.txt", "content": "y"}),
                    }]),
                    usage: None,
                })
            }
        }

        let registry = ProviderRegistry::from_providers(vec![Box::new(WriteProvider)]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
        };
        let tools = default_tool_registry();
        let (text, _, _) = run_agent(
            "tulis",
            Some("writemock"),
            &registry,
            &config,
            Vec::new(),
            &tools,
            None,
            PermissionMode::Breeze,
            AgentMode::Plan,
            0,
        )
        .await
        .unwrap();
        assert!(text.contains("Mode plan"), "harus ditolak: {text}");
    }

    #[tokio::test]
    async fn test_bash_denied_without_permission() {
        let registry = ProviderRegistry::from_providers(vec![Box::new(BashProvider)]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
        };
        let tools = default_tool_registry();
        let (text, _, _usage) = run_agent(
            "jalankan",
            Some("bashmock"),
            &registry,
            &config,
            Vec::new(),
            &tools,
            None,
            PermissionMode::Breeze,
            AgentMode::Build,
            0,
        )
        .await
        .unwrap();
        assert!(text.contains("Ditolak"), "harus ditolak: {text}");
        assert!(!text.contains("dijalankan"));
    }

    #[tokio::test]
    async fn test_bash_allowed_with_flag() {
        let registry = ProviderRegistry::from_providers(vec![Box::new(BashProvider)]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
        };
        let tools = default_tool_registry();
        let (text, _, _usage) = run_agent(
            "jalankan",
            Some("bashmock"),
            &registry,
            &config,
            Vec::new(),
            &tools,
            None,
            PermissionMode::Hurricane,
            AgentMode::Build,
            0,
        )
        .await
        .unwrap();
        assert!(text.contains("dijalankan"), "harus jalan: {text}");
    }

    #[tokio::test]
    async fn test_agent_loop_stops_at_max_iterations() {
        struct Looping;
        #[async_trait]
        impl Provider for Looping {
            fn name(&self) -> &str {
                "loop"
            }
            async fn chat_complete(
                &self,
                _m: &[Message],
                _t: &[Tool],
                _d: Option<DeltaFn<'_>>,
            ) -> Result<Completion> {
                Ok(Completion {
                    text: None,
                    tool_calls: Some(vec![ToolCall {
                        id: "c".to_string(),
                        name: "ls".to_string(),
                        arguments: Value::Null,
                    }]),
                    usage: None,
                })
            }
        }

        let registry = ProviderRegistry::from_providers(vec![Box::new(Looping)]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: Some(3),
        };
        let tools = default_tool_registry();

        let err = run_agent(
            "x",
            Some("loop"),
            &registry,
            &config,
            Vec::new(),
            &tools,
            None,
            PermissionMode::Breeze,
            AgentMode::Build,
            0,
        )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("batas maksimum 3"));
    }
}
