use anyhow::{Context, Result};
use clap::Parser;
use legus_provider::Message;
use legus_runtime::{
    default_tool_registry, run_agent, AgentMode, PermissionMode,
};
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

    /// Jalankan satu prompt tanpa TUI, cetak jawaban ke stdout
    #[arg(long = "print", value_name = "prompt")]
    prompt: Option<String>,

    /// Dengan --print: keluarkan JSON, bukan teks biasa
    #[arg(long)]
    json: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let perms = PermissionMode::parse(&cli.permissions)
        .with_context(|| format!("preset izin tidak dikenal: {}", cli.permissions))?;

    let resume = if let Some(id) = cli.session.clone() {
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

    if let Some(prompt) = cli.prompt.as_deref() {
        return run_once(prompt, cli.provider.as_deref(), resume.as_deref(), perms, cli.json)
            .await;
    }

    legus_tui::run(cli.provider.as_deref(), resume.as_deref(), perms).await
}

/// Jalur non-interaktif: satu prompt, hasil ke stdout, pesan disimpan ke sesi.
async fn run_once(
    prompt: &str,
    provider_name: Option<&str>,
    session_id: Option<&str>,
    perms: PermissionMode,
    json: bool,
) -> Result<()> {
    let config = legus_config::AppConfig::load().context("Gagal memuat konfigurasi")?;
    let registry = legus_provider::ProviderRegistry::from_config(&config)
        .context("Gagal menginisialisasi provider")?;
    let tools = default_tool_registry();

    let mut store =
        SessionStore::open(&PathBuf::from("legus.db")).context("Gagal membuka database sesi")?;
    let sid = session_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    store.ensure_session(&sid)?;

    // Riwayat diambil sebelum prompt ini disimpan, agar tidak terkirim dua kali.
    let history: Vec<Message> = store
        .get_messages(&sid)?
        .into_iter()
        .filter(|m| m.role != "tool")
        .map(|m| match m.role.as_str() {
            "user" => Message::user(&m.content),
            _ => Message::assistant(&m.content),
        })
        .collect();
    let existing = history.len();

    store.add_message(&sid, "user", prompt)?;
    let (text, all, _usage) = run_agent(
        prompt,
        provider_name,
        &registry,
        &config,
        history,
        &tools,
        None,
        perms,
        AgentMode::Build,
        None,
        0,
    )
    .await?;

    // Pesan baru: buang system prompt dan prompt user yang sudah disimpan.
    for m in all
        .iter()
        .filter(|m| m.role != "system")
        .skip(existing)
        .skip(1)
    {
        let _ = store.add_message(&sid, &m.role, &m.content);
    }

    if json {
        println!("{}", serde_json::json!({ "session": sid, "text": text }));
    } else {
        println!("{text}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_headless_flags_parse() {
        let cli = Cli::try_parse_from(["legus", "--print", "halo", "--json"]).unwrap();
        assert_eq!(cli.prompt.as_deref(), Some("halo"));
        assert!(cli.json);
        assert_eq!(cli.permissions, "gale");
    }

    #[test]
    fn test_provider_short_flag_is_p() {
        let cli = Cli::try_parse_from(["legus", "-p", "groq"]).unwrap();
        assert_eq!(cli.provider.as_deref(), Some("groq"));
        assert!(cli.prompt.is_none());
    }
}
