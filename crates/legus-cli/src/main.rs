use anyhow::{Context, Result};
use clap::Parser;
use legus_runtime::PermissionMode;
use legus_session::SessionStore;
use std::path::PathBuf;

/// Legus — agen coding berbasis TUI. Menjalankan tanpa argumen membuka TUI.
#[derive(Parser, Debug)]
#[command(author, version, about = "Agen coding TUI berbasis Rust", long_about = None)]
struct Cli {
    /// Nama provider awal (misal: groq, openai, ollama)
    #[arg(long, short = 'p')]
    provider: Option<String>,

    /// ID sesi yang dibuka
    #[arg(long)]
    session: Option<String>,

    /// Lanjutkan sesi yang terakhir dipakai
    #[arg(long = "continue", short = 'c')]
    continue_last: bool,

    /// Preset izin awal: breeze, gale, atau hurricane
    #[arg(long, value_name = "preset", default_value = "gale")]
    permissions: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let perms = PermissionMode::parse(&cli.permissions)
        .with_context(|| format!("preset izin tidak dikenal: {}", cli.permissions))?;

    let resume = if let Some(id) = cli.session {
        Some(id)
    } else if cli.continue_last {
        let store =
            SessionStore::open(&PathBuf::from("legus.db")).context("Gagal membuka database sesi")?;
        store
            .list_sessions()?
            .into_iter()
            .next()
            .map(|(id, _)| id)
    } else {
        None
    };

    legus_tui::run(cli.provider.as_deref(), resume.as_deref(), perms).await
}
