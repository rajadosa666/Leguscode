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
    /// Jalankan agent dengan satu prompt (non-interaktif)
    #[command(subcommand)]
    command: Commands,
}

#[derive(clap::Subcommand, Debug)]
enum Commands {
    /// Jalankan agent dengan prompt tunggal
    Run {
        /// Promt untuk dijalankan oleh agent
        prompt: String,

        /// Nama provider yang digunakan (misal: openai, ollama)
        #[arg(long, short = 'p')]
        provider: Option<String>,

        /// ID sesi untuk dilanjutkan (jika tidak ada, sesi baru dibuat)
        #[arg(long)]
        session: Option<String>,
    },

    /// Jalankan TUI interaktif
    Tui {
        /// Nama provider yang digunakan (misal: openai, ollama)
        #[arg(long, short = 'p')]
        provider: Option<String>,

        /// ID sesi untuk dimuat
        #[arg(long)]
        session: Option<String>,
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

    match cli.command {
        Commands::Run { prompt, provider, session } => {
            // Muat pesan dari sesi yang ada
            let sid = session
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().to_string());

            // Pastikan sesi sudah ada di database
            session_store.ensure_session(&sid)?;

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
            let (result, all_messages) = run_agent(
                &prompt,
                provider.as_deref(),
                &registry,
                &config,
                messages,
                &tool_registry,
                None,
            )
            .await?;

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
            Ok(())
        }
        Commands::Tui { provider, session } => {
            legus_tui::run(provider.as_deref(), session.as_deref()).await
        }
    }
}
