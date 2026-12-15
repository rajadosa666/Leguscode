use anyhow::{Context, Result};
use clap::Parser;
use legus_config::AppConfig;
use legus_provider::Message;
use legus_provider::ProviderRegistry;
use legus_runtime::{default_tool_registry, run_agent};
use legus_session::SessionStore;
use std::path::PathBuf;
use uuid::Uuid;

/// Legus — CLI agen coding yang mendukung semua LLM API melalui adapter OpenAI-compatible.
#[derive(Parser, Debug)]
#[command(author, version, about = "CLI agen coding Rust dengan dukungan multi-provider LLM", long_about = None)]
struct Cli {
    /// Nama provider (misal: groq, openai, ollama)
    #[arg(long, short = 'p', global = true)]
    provider: Option<String>,

    /// ID sesi yang dipakai atau dilanjutkan
    #[arg(long, global = true)]
    session: Option<String>,

    /// Lanjutkan sesi yang terakhir dipakai
    #[arg(long = "continue", short = 'c', global = true)]
    continue_last: bool,

    /// Tanpa subcommand, Legus langsung membuka TUI.
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(clap::Subcommand, Debug)]
enum Commands {
    /// Jalankan agent dengan prompt tunggal
    Run {
        /// Promt untuk dijalankan oleh agent
        prompt: String,

        /// Tampilkan teks secara streaming ke stderr saat respons berjalan
        #[arg(long)]
        stream: bool,

        /// Izinkan agent menjalankan perintah shell tanpa konfirmasi
        #[arg(long)]
        allow_shell: bool,

        /// Mode plan: hanya membaca, tanpa mengubah berkas
        #[arg(long)]
        plan: bool,

        /// Preset izin: breeze, gale, atau hurricane
        #[arg(long, value_name = "preset")]
        permissions: Option<String>,
    },

    /// Jalankan TUI interaktif (sama dengan menjalankan legus tanpa argumen)
    Tui,

    /// Batalkan perubahan berkas terakhir
    Undo,

    /// Kembali ke pesan sebelum permintaan terakhir (berkas tidak diubah)
    Rewind,

    /// Kelola sesi tersimpan
    Sessions {
        /// Hapus sesi dengan ID tertentu
        #[arg(long, short = 'd')]
        delete: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Muat konfigurasi
    let config = AppConfig::load().context("Gagal memuat konfigurasi")?;

    // Buka database sesi
    let db_path = PathBuf::from("legus.db");
    let mut session_store = SessionStore::open(&db_path).context("Gagal membuka database sesi")?;

    // Inisialisasi provider registry
    let registry = ProviderRegistry::from_config(&config).context("Gagal menginisialisasi provider")?;

    // Inisialisasi tool registry
    let tool_registry = default_tool_registry();

    // Sesi efektif: --session, atau --continue, atau baru.
    let resume: Option<String> = if let Some(id) = cli.session.clone() {
        Some(id)
    } else if cli.continue_last {
        session_store.list_sessions()?.into_iter().next().map(|(id, _)| id)
    } else {
        None
    };

    let Some(command) = cli.command else {
        // `legus` tanpa argumen: buka TUI seperti opencode/crush.
        return legus_tui::run(cli.provider.as_deref(), resume.as_deref()).await;
    };

    match command {
        Commands::Run { prompt, stream, allow_shell, plan, permissions } => {
            let sid = resume
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().to_string());

            // Pastikan sesi sudah ada di database
            session_store.ensure_session(&sid)?;
            // Titik balik dicatat sebelum pesan baru ditambahkan.
            session_store.checkpoint(&sid)?;

            let existing = session_store.get_messages(sid.as_str())?;
            // Hanya putar ulang percakapan teks. Pesan tool dan pesan assistant
            // kosong tidak dapat direkonstruksi tanpa tool_call_id/tool_calls
            // yang dipersist, dan provider menolaknya bila dikirim ulang.
            let messages: Vec<Message> = existing
                .into_iter()
                .filter(|m| m.role != "tool" && !(m.role == "assistant" && m.content.trim().is_empty()))
                .map(|m| match m.role.as_str() {
                    "user" => Message::user(&m.content),
                    "assistant" => Message::assistant(&m.content),
                    _ => Message::system(&m.content),
                })
                .collect();

            let existing_count = messages.len();

            // Bila --stream dipakai, teruskan delta teks ke stderr sambil berjalan.
            let (tx, drain) = if stream {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let handle = tokio::spawn(async move {
                    while let Some(ev) = rx.recv().await {
                        if let legus_runtime::UiEvent::AssistantText(s) = ev {
                            eprint!("{s}");
                        }
                    }
                });
                (Some(tx), Some(handle))
            } else {
                (None, None)
            };

            let run_result = run_agent(
                &prompt,
                cli.provider.as_deref(),
                &registry,
                &config,
                messages,
                &tool_registry,
                tx,
                if allow_shell {
                    legus_runtime::PermissionMode::Hurricane
                } else {
                    permissions
                        .as_deref()
                        .and_then(legus_runtime::PermissionMode::parse)
                        .unwrap_or(legus_runtime::PermissionMode::Gale)
                },
                if plan {
                    legus_runtime::AgentMode::Plan
                } else {
                    legus_runtime::AgentMode::Build
                },
                0,
            )
            .await;

            if let Some(handle) = drain {
                let _ = handle.await;
            }

            let (result, all_messages, usage) = run_result?;

            // Simpan pesan baru. System prompt dibuang dulu agar index
            // existing_count tetap sejajar, dan tidak menumpuk di database.
            for m in all_messages
                .iter()
                .filter(|m| m.role != "system")
                .skip(existing_count)
            {
                session_store.add_message(&sid, m.role.as_str(), m.content.as_str())?;
            }

            println!("{}", result);
            if usage.total() > 0 {
                if usage.cost_usd > 0.0 {
                    eprintln!(
                        "[token: {} masuk, {} keluar, {} total, ~${:.6}]",
                        usage.prompt_tokens,
                        usage.completion_tokens,
                        usage.total(),
                        usage.cost_usd
                    );
                } else {
                    eprintln!(
                        "[token: {} masuk, {} keluar, {} total]",
                        usage.prompt_tokens,
                        usage.completion_tokens,
                        usage.total()
                    );
                }
            }
            Ok(())
        }
        Commands::Tui => legus_tui::run(cli.provider.as_deref(), resume.as_deref()).await,
        Commands::Rewind => {
            let Some(id) = resume.clone() else {
                println!("Sebutkan sesi: legus rewind --session <id>");
                return Ok(());
            };
            session_store.ensure_session(&id)?;
            match session_store.rewind(&id)? {
                Some(n) => println!("Kembali ke titik balik: {n} pesan dihapus."),
                None => println!("Tidak ada titik balik untuk sesi {id}."),
            }
            Ok(())
        }
        Commands::Undo => {
            match legus_tools::undo_last() {
                Ok(msg) => println!("{msg}"),
                Err(e) => println!("{e}"),
            }
            Ok(())
        }
        Commands::Sessions { delete } => {
            match delete {
                Some(id) => {
                    session_store.delete_session(&id)?;
                    println!("Sesi {id} dihapus.");
                }
                None => {
                    let list = session_store.list_sessions()?;
                    if list.is_empty() {
                        println!("Belum ada sesi.");
                    } else {
                        for (id, updated) in list {
                            println!("{id}  ({updated})");
                        }
                    }
                }
            }
            Ok(())
        }
    }
}
