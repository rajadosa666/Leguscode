pub mod lsp;
pub mod mcp;

/// Klien LSP yang hidup lintas prompt (satu proses per bahasa).
pub type LspPool =
    std::sync::Arc<tokio::sync::Mutex<std::collections::HashMap<String, lsp::LspClient>>>;

use anyhow::{Context, Result};
use legus_config::{AppConfig, RuleAction};
use serde_json::Value;
use std::path::{Path, PathBuf};
use legus_provider::{DeltaFn, Message, Provider, ProviderRegistry, Tool, ToolFunction, Usage};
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
            AgentMode::Plan => matches!(
                tool,
                "read"
                    | "ls"
                    | "grep"
                    | "glob"
                    | "git"
                    | "todo"
                    | "webfetch"
                    | "definition"
                    | "references"
                    | "diagnostics"
            ),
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

/// Status satu server MCP untuk ditampilkan di TUI.
#[derive(Debug, Clone)]
pub struct McpServerStatus {
    pub name: String,
    pub detail: String,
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
    /// Status koneksi server MCP.
    McpStatus(Vec<McpServerStatus>),
    /// Riwayat yang sudah diringkas lewat `/compact`.
    Compacted(Vec<Message>),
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
        if let Ok(mut f) = std::fs::File::open(rel) {
            // Baca maksimum 4000 byte agar @berkas-besar tidak memakan memori.
            use std::io::Read;
            let mut buf: Vec<u8> = Vec::new();
            if f.by_ref().take(4000).read_to_end(&mut buf).is_ok() {
                let content = String::from_utf8_lossy(&buf);
                let limited: String = content.chars().take(4000).collect();
                extra.push_str(&format!("\n\n--- isi {rel} ---\n{limited}"));
            }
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
    prompt.push_str(&project_rules());
    prompt
}

/// Aturan proyek: AGENTS.md global, lalu dari akar folder sampai cwd.
///
/// Cwd dibaca terakhir supaya aturan paling dekat menang. Baris `@import path`
/// diambil relatif terhadap berkas pemiliknya, maksimal lima berkas.
fn project_rules() -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
    let global = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".config/legus/AGENTS.md"));
    project_rules_from(&cwd, global.as_deref())
}

fn project_rules_from(root: &Path, global: Option<&Path>) -> String {
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(path) = global {
        files.push(path.to_path_buf());
    }

    let mut dirs: Vec<PathBuf> = root.ancestors().map(|p| p.to_path_buf()).collect();
    dirs.reverse();
    for dir in dirs {
        let current = dir.join("AGENTS.md");
        if current.exists() {
            files.push(current);
        } else if dir.join("AGENT.md").exists() {
            files.push(dir.join("AGENT.md"));
        }
    }

    let mut out = String::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        out.push_str(&format!("\n\n=== ATURAN PROYEK ({}) ===\n", path.display()));
        out.push_str(&ringkas(text, 4000));
        out.push_str(&imports(&path, text));
    }
    out
}

fn imports(owner: &Path, text: &str) -> String {
    let base = owner.parent().unwrap_or(Path::new("."));
    let mut out = String::new();
    let mut count = 0;
    for line in text.lines() {
        let Some(rel) = line.trim().strip_prefix("@import ") else {
            continue;
        };
        if count >= 5 {
            break;
        }
        let path = base.join(rel.trim());
        let Ok(extra) = std::fs::read_to_string(&path) else {
            continue;
        };
        let extra = extra.trim();
        if extra.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "\n\n--- import {} ---\n{}",
            path.display(),
            ringkas(extra, 4000)
        ));
        count += 1;
    }
    out
}

/// True bila subperintah git mengubah repo (bukan sekadar membaca).
fn git_mutates(args: &Value) -> bool {
    let sub = args
        .get("args")
        .and_then(|a| a.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("");
    matches!(sub, "add" | "commit" | "branch")
}

/// Label perintah untuk kotak izin di TUI.
fn command_label(name: &str, args: &Value) -> String {
    if name == "bash" {
        return args
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
    }
    format!(
        "{name} {}",
        args.get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("(tanpa path)")
    )
}

/// Minta izin ke pengguna. Tanpa UI, shell ditolak kecuali preset hurricane.
async fn ask_permission(
    tx: Option<&mpsc::UnboundedSender<UiEvent>>,
    perms: PermissionMode,
    tool: &str,
    command: String,
) -> bool {
    match tx {
        Some(tx) => {
            let (otx, orx) = tokio::sync::oneshot::channel();
            let _ = tx.send(UiEvent::Permission { command, reply: otx });
            orx.await.unwrap_or(false)
        }
        None => !(tool == "bash" && perms != PermissionMode::Hurricane),
    }
}

/// Jalankan tool sinkron tanpa menahan worker runtime bila runtime multi-thread.
fn run_blocking<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let multi = tokio::runtime::Handle::try_current()
        .map(|h| matches!(h.runtime_flavor(), tokio::runtime::RuntimeFlavor::MultiThread))
        .unwrap_or(false);
    if multi {
        tokio::task::block_in_place(f)
    } else {
        f()
    }
}

/// Jalankan satu hook shell; kembalikan (exit code, output gabungan).
fn run_hook(command: &str, tool: &str, args: &Value) -> (i32, String) {
    const HOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    let (shell, flag) = legus_tools::shell_command();
    let mut cmd = std::process::Command::new(shell);
    cmd.arg(flag)
        .arg(command)
        .env("LEGUS_TOOL", tool)
        .env("LEGUS_ARGS", serde_json::to_string(args).unwrap_or_default())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let Ok(mut child) = cmd.spawn() else {
        return (-1, String::new());
    };

    let deadline = std::time::Instant::now() + HOOK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                let out = child
                    .wait_with_output()
                    .map(|o| {
                        let mut text = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        if !err.is_empty() {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(&err);
                        }
                        text
                    })
                    .unwrap_or_default();
                return (code, out);
            }
            Ok(None) => {}
            Err(_) => return (-1, String::new()),
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            return (-1, "hook melewati batas waktu".to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// True bila URL http(s) dan host-nya bukan lokal atau privat.
fn url_allowed(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    if matches!(host.as_str(), "localhost" | "::1")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified())
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            // fc00::/7 adalah alamat lokal unik (setara IP privat).
            let first = ip.segments()[0];
            !(ip.is_loopback() || ip.is_unspecified() || (first & 0xfe00) == 0xfc00)
        }
        Err(_) => true,
    }
}

/// Ambil isi URL publik, dipotong 200 KB.
async fn fetch_url(url: &str) -> Result<String> {
    if !url_allowed(url) {
        return Err(anyhow::anyhow!(
            "URL harus http(s) dan bukan host lokal atau privat"
        ));
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()?;
    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow::anyhow!("status {}", resp.status()));
    }
    let bytes = resp.bytes().await?;
    let cut = bytes.len().min(200_000);
    Ok(String::from_utf8_lossy(&bytes[..cut]).to_string())
}

/// Jalankan tool LSP (`definition`, `references`, `diagnostics`) dengan
/// server per bahasa yang dijalankan malas dan disimpan di `clients`.
#[allow(clippy::too_many_arguments)]
async fn run_lsp_tool(
    name: &str,
    args: &Value,
    pool: &LspPool,
    config: &AppConfig,
    free_paths: bool,
) -> Result<String> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' diperlukan untuk tool {name}"))?;

    if !free_paths && (path.starts_with('/') || path.contains("..") || Path::new(path).is_absolute()) {
        anyhow::bail!("Path di luar folder kerja tidak diizinkan di preset ini.");
    }

    let lang = legus_config::language_for_path(path)
        .ok_or_else(|| anyhow::anyhow!("bahasa berkas '{path}' tidak dikenal untuk LSP"))?;
    let server = config
        .lsp
        .get(lang)
        .ok_or_else(|| anyhow::anyhow!("server LSP untuk bahasa {lang} belum diatur di legus.json (lsp.{lang})"))?;

    let mut clients = pool.lock().await;
    if !clients.contains_key(lang) {
        let root = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
        let client = lsp::LspClient::start(server, &root).await?;
        clients.insert(lang.to_string(), client);
    }
    let client = clients.get_mut(lang).unwrap();
    client.open_document(Path::new(path), lang).await?;

    match name {
        "definition" => {
            let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(1).saturating_sub(1) as u32;
            let ch = args.get("column").and_then(|v| v.as_u64()).unwrap_or(1).saturating_sub(1) as u32;
            let locs = client.definition(Path::new(path), line, ch).await?;
            Ok(if locs.is_empty() { "definisi tidak ditemukan".to_string() } else { locs.join("\n") })
        }
        "references" => {
            let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(1).saturating_sub(1) as u32;
            let ch = args.get("column").and_then(|v| v.as_u64()).unwrap_or(1).saturating_sub(1) as u32;
            let decl = args.get("include_declaration").and_then(|v| v.as_bool()).unwrap_or(false);
            let locs = client.references(Path::new(path), line, ch, decl).await?;
            Ok(if locs.is_empty() { "tidak ada referensi".to_string() } else { locs.join("\n") })
        }
        _ => {
            let diags = client.diagnostics(Path::new(path)).await;
            Ok(if diags.is_empty() {
                "tidak ada diagnostik".to_string()
            } else {
                diags.join("\n")
            })
        }
    }
}

/// Jenis panggilan MCP di balik satu nama tool `mcp__<server>__<x>`.
#[derive(Clone)]
enum McpKind {
    Tool(String),
    ResourcesList,
    ResourceRead,
    PromptsList,
    PromptGet,
}

/// Susun tool yang ditawarkan untuk satu server MCP: tool asli server, plus
/// tool sintetis untuk resources dan prompts bila server mengiklankannya.
fn mcp_tool_specs(server: &str, client: &mcp::McpClient) -> Vec<(String, McpKind, Tool)> {
    let mk = |name: String, description: &str, parameters: serde_json::Value| Tool {
        r#type: "function".to_string(),
        function: ToolFunction {
            name,
            description: description.to_string(),
            parameters,
        },
    };
    let mut out = Vec::new();
    for t in client.tools() {
        let full = format!("mcp__{server}__{}", t.name);
        out.push((
            full.clone(),
            McpKind::Tool(t.name.clone()),
            mk(full, &t.description, t.parameters.clone()),
        ));
    }
    if client.supports_resources() {
        let n = format!("mcp__{server}__list_resources");
        out.push((
            n.clone(),
            McpKind::ResourcesList,
            mk(n, "Daftar resource yang disediakan server MCP", serde_json::json!({"type":"object","properties":{}})),
        ));
        let n = format!("mcp__{server}__read_resource");
        out.push((
            n.clone(),
            McpKind::ResourceRead,
            mk(
                n,
                "Baca isi satu resource MCP berdasarkan uri",
                serde_json::json!({"type":"object","properties":{"uri":{"type":"string"}},"required":["uri"]}),
            ),
        ));
    }
    if client.supports_prompts() {
        let n = format!("mcp__{server}__list_prompts");
        out.push((
            n.clone(),
            McpKind::PromptsList,
            mk(n, "Daftar prompt yang disediakan server MCP", serde_json::json!({"type":"object","properties":{}})),
        ));
        let n = format!("mcp__{server}__get_prompt");
        out.push((
            n.clone(),
            McpKind::PromptGet,
            mk(
                n,
                "Ambil satu prompt MCP beserta hasil ekspansinya",
                serde_json::json!({"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object"}},"required":["name"]}),
            ),
        ));
    }
    out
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
    mcp: Option<&std::sync::Arc<tokio::sync::Mutex<mcp::McpManager>>>,
    depth: usize,
) -> Result<(String, Vec<Message>, Usage)> {
    run_agent_with(
        prompt,
        provider_name,
        registry,
        config,
        messages,
        tool_registry,
        tx,
        perms,
        mode,
        mcp,
        None,
        depth,
    )
    .await
}

/// Seperti `run_agent`, tetapi klien MCP dan LSP dipegang pemanggil agar
/// dipakai ulang untuk prompt berikutnya.
#[allow(clippy::too_many_arguments)]
pub async fn run_agent_with(
    prompt: &str,
    provider_name: Option<&str>,
    registry: &ProviderRegistry,
    config: &AppConfig,
    messages: Vec<Message>,
    tool_registry: &ToolRegistry,
    tx: Option<mpsc::UnboundedSender<UiEvent>>,
    perms: PermissionMode,
    mode: AgentMode,
    mcp: Option<&std::sync::Arc<tokio::sync::Mutex<mcp::McpManager>>>,
    lsp_pool: Option<&LspPool>,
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

    let mut tools: Vec<Tool> = tool_registry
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
    // Klien LSP dipegang pemanggil bila ada; tanpa itu pakai pool lokal.
    let local_pool: LspPool = std::sync::Arc::new(tokio::sync::Mutex::new(
        std::collections::HashMap::new(),
    ));
    let pool: &LspPool = lsp_pool.unwrap_or(&local_pool);

    // Aturan `permission` dari legus.json; kosong berarti ikut preset.
    let rules = legus_config::load_permission_rules().unwrap_or_default();
    // Hook shell dari legus.json; kosong berarti tidak ada.
    let hooks = legus_config::load_hooks();
    // Ingat izin per kunci aturan selama satu permintaan berjalan.
    let mut rule_approved: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Klien MCP dimiliki pemanggil (TUI) dan dipakai ulang lintas prompt.
    let mut mcp_owner: std::collections::HashMap<String, (String, McpKind)> =
        std::collections::HashMap::new();
    let mut mcp_tools: Vec<Tool> = Vec::new();
    if let Some(mcp) = mcp {
        let mgr = mcp.lock().await;
        for (server, client) in &mgr.clients {
            for (name, kind, tool) in mcp_tool_specs(server, client) {
                mcp_owner.insert(name, (server.clone(), kind));
                mcp_tools.push(tool);
            }
        }
    }
    let base_tools = tools.clone();
    let provider_label = provider.name().to_string();
    let mut total_usage = Usage::default();

    let mut mcp_approved: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Tool MCP tidak ditawarkan di mode plan: isinya di luar kendali kita.
    if mode == AgentMode::Build {
        tools.extend(mcp_tools.clone());
    }

    for _ in 0..max_iterations {
        if let Some(ref tx) = tx {
            let _ = tx.send(UiEvent::Status("thinking...".to_string()));
        }

        // Ringkas riwayat bila melewati ambang konteks.
        let budget = config.compact_at_tokens();
        if estimate_tokens(&all_messages) > budget {
            let keep_tail_chars = budget * 4 / 2;
            let mut guard = 0;
            while estimate_tokens(&all_messages) > budget && guard < 3 {
                guard += 1;
                let Some((sys, middle, tail)) =
                    split_for_compaction(&all_messages, keep_tail_chars)
                else {
                    break;
                };

                if let Some(ref tx) = tx {
                    let _ = tx.send(UiEvent::Status("meringkas konteks…".to_string()));
                }

                match summarize(provider, &middle).await {
                    Ok(summary) => {
                        let mut next = sys;
                        next.push(Message::user(&format!(
                            "[Ringkasan percakapan sebelumnya]\n{summary}"
                        )));
                        next.extend(tail);
                        all_messages = next;
                    }
                    Err(_) => break,
                }
            }

            // Cadangan bila ringkasan gagal: potong jumlah pesan seperti dulu.
            // Tetapi jangan potong bila sudah ada ringkasan, karena pesan itu
            // berada di awal dan akan ikut terbuang.
            let has_summary = all_messages
                .iter()
                .any(|m| m.content.starts_with("[Ringkasan percakapan sebelumnya]"));
            if !has_summary
                && estimate_tokens(&all_messages) > budget
                && all_messages.len() > MAX_MESSAGES
            {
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
                while trimmed.first().map(|m| m.role == "tool").unwrap_or(false) {
                    trimmed.remove(0);
                }
                all_messages = system_messages.into_iter().chain(trimmed).collect();
            }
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
                // Hook pretool: exit code 2 menolak panggilan tool ini.
                let mut hook_denied = false;
                for hook in &hooks.pretool {
                    let (code, out) = run_hook(hook, &tool_call.name, &tool_call.arguments);
                    if code != 2 {
                        continue;
                    }
                    let msg = if out.is_empty() {
                        format!("Ditolak hook: {hook}")
                    } else {
                        format!("Ditolak hook: {out}")
                    };
                    all_messages.push(Message::tool(&tool_call.id, &msg));
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::AssistantText(format!(
                            "\n[Tool: {}]\n{msg}\n",
                            tool_call.name
                        )));
                    } else {
                        eprintln!("[Tool: {}]\n{msg}", tool_call.name);
                    }
                    hook_denied = true;
                    break;
                }
                if hook_denied {
                    continue;
                }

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

                    let nested = Box::pin(run_agent_with(
                        sub_prompt,
                        Some(provider.name()),
                        registry,
                        config,
                        Vec::new(),
                        tool_registry,
                        None,
                        PermissionMode::Breeze,
                        AgentMode::Plan,
                        None,
                        lsp_pool,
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

                // Mode plan hanya boleh membaca: git yang mengubah repo ditolak.
                if mode == AgentMode::Plan
                    && tool_call.name == "git"
                    && git_mutates(&tool_call.arguments)
                {
                    let msg =
                        "Mode plan: git add/commit/branch tidak dijalankan. Tekan tab untuk mode build.";
                    all_messages.push(Message::tool(&tool_call.id, msg));
                    continue;
                }

                // Tool LSP dijalankan oleh runtime karena butuh proses server.
                if matches!(tool_call.name.as_str(), "definition" | "references" | "diagnostics") {
                    let out = match run_lsp_tool(
                        &tool_call.name,
                        &tool_call.arguments,
                        pool,
                        config,
                        perms.free_paths(),
                    )
                    .await
                    {
                        Ok(text) => text,
                        Err(e) => format!("LSP: {e}"),
                    };
                    all_messages.push(Message::tool(&tool_call.id, &out));
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::AssistantText(format!(
                            "\n[Tool: {}]\n{}\n",
                            tool_call.name,
                            ringkas(&out, 400)
                        )));
                    } else {
                        eprintln!("[Tool: {}]\n{}\n", tool_call.name, ringkas(&out, 400));
                    }
                    continue;
                }

                // Tool webfetch dijalankan runtime karena butuh HTTP client.
                if tool_call.name == "webfetch" {
                    let url = tool_call
                        .arguments
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let out = match fetch_url(url).await {
                        Ok(text) => text,
                        Err(e) => format!("Webfetch: {e}"),
                    };
                    all_messages.push(Message::tool(&tool_call.id, &out));
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::AssistantText(format!(
                            "\n[Tool: webfetch]\n{}\n",
                            ringkas(&out, 400)
                        )));
                    } else {
                        eprintln!("[Tool: webfetch]\n{}", ringkas(&out, 400));
                    }
                    continue;
                }

                // Tool MCP dijalankan runtime karena butuh proses server.
                if let Some((server, kind)) = mcp_owner.get(&tool_call.name).cloned() {
                    let rule = legus_config::decide_rule(
                        &rules,
                        &format!("mcp:{server}"),
                        &tool_call.name,
                    );
                    let by_rule = matches!(rule, Some((RuleAction::Deny, _)));
                    let mut allowed = match rule {
                        Some((RuleAction::Deny, _)) => false,
                        Some((RuleAction::Allow, _)) => true,
                        _ => mcp_approved.contains(&server) || !perms.asks_shell(),
                    };
                    if !allowed && !by_rule && tx.is_some() {
                        let label = format!("MCP {server}: {}", tool_call.name);
                        if ask_permission(tx.as_ref(), perms, "mcp", label).await {
                            mcp_approved.insert(server.clone());
                            allowed = true;
                        }
                    }

                    let out = if allowed {
                        let args = tool_call.arguments.clone();
                        let mut refreshed = false;
                        let result = match mcp {
                            Some(mcp) => {
                                let mut mgr = mcp.lock().await;
                                let result = match mgr.clients.get_mut(&server) {
                                    Some(c) => match kind {
                                        McpKind::Tool(name) => c.call(&name, args.clone()).await,
                                        McpKind::ResourcesList => c.resources_list().await,
                                        McpKind::ResourceRead => match args.get("uri").and_then(|v| v.as_str()) {
                                            Some(uri) => c.resource_read(uri).await,
                                            None => Err(anyhow::anyhow!("'uri' diperlukan")),
                                        },
                                        McpKind::PromptsList => c.prompts_list().await,
                                        McpKind::PromptGet => match args.get("name").and_then(|v| v.as_str()) {
                                            Some(name) => {
                                                let a = args.get("arguments").cloned().unwrap_or(serde_json::json!({}));
                                                c.prompt_get(name, a).await
                                            }
                                            None => Err(anyhow::anyhow!("'name' diperlukan")),
                                        },
                                    },
                                    None => Err(anyhow::anyhow!("Server MCP {server} tidak tersedia")),
                                };

                                // Server bisa mengirim notifications/*/list_changed.
                                if let Some(c) = mgr.clients.get_mut(&server) {
                                    if c.dirty() {
                                        c.clear_dirty();
                                        refreshed = c.refresh_tools().await.is_ok();
                                    }
                                }
                                // Server yang mati di tengah sesi dicoba dihubungkan
                                // ulang agar panggilan berikutnya tidak ikut gagal.
                                if result.is_err() && mgr.restart(&server).await.is_some() {
                                    refreshed = true;
                                }
                                if refreshed {
                                    mcp_owner.clear();
                                    mcp_tools.clear();
                                    for (srv, cl) in &mgr.clients {
                                        for (name, kind, tool) in mcp_tool_specs(srv, cl) {
                                            mcp_owner.insert(name, (srv.clone(), kind));
                                            mcp_tools.push(tool);
                                        }
                                    }
                                }
                                result
                            }
                            None => Err(anyhow::anyhow!("Server MCP {server} tidak tersedia")),
                        };
                        if refreshed {
                            tools = base_tools.clone();
                            if mode == AgentMode::Build {
                                tools.extend(mcp_tools.clone());
                            }
                        }
                        match result {
                            Ok(text) => text,
                            Err(e) => format!("MCP error: {e}"),
                        }
                    } else if by_rule {
                        "Ditolak aturan izin.".to_string()
                    } else {
                        "Ditolak pengguna.".to_string()
                    };

                    all_messages.push(Message::tool(&tool_call.id, &out));
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::AssistantText(format!(
                            "\n[Tool: {}]\n{}\n",
                            tool_call.name,
                            ringkas(&out, 400)
                        )));
                    } else {
                        eprintln!("[Tool: {}]\n{}\n", tool_call.name, ringkas(&out, 400));
                    }
                    continue;
                }

                // Aturan `permission` menang atas preset; tanpa aturan ikut preset.
                let detail = match tool_call.name.as_str() {
                    "bash" | "write" | "edit" => tool_call
                        .arguments
                        .get(if tool_call.name == "bash" {
                            "command"
                        } else {
                            "path"
                        })
                        .and_then(|v| v.as_str())
                        .unwrap_or(""),
                    "git" => tool_call
                        .arguments
                        .get("args")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|v| v.as_str())
                        .unwrap_or(""),
                    _ => "",
                };
                let rule = legus_config::decide_rule(&rules, &tool_call.name, detail);
                let preset_ask = match tool_call.name.as_str() {
                    "bash" => perms.asks_shell(),
                    "write" | "edit" => perms.asks_write(),
                    // git yang mengubah repo ikut aturan tulis, bukan baca.
                    "git" if git_mutates(&tool_call.arguments) => perms.asks_write(),
                    _ => false,
                };

                let denied: Option<String> = if matches!(rule, Some((RuleAction::Deny, _))) {
                    Some(format!("Ditolak aturan izin: {}", tool_call.name))
                } else {
                    let (need_ask, key) = match rule {
                        Some((RuleAction::Allow, _)) => (false, None),
                        Some((RuleAction::Ask, key)) => {
                            (!rule_approved.contains(key), Some(key.to_string()))
                        }
                        _ => (preset_ask, None),
                    };
                    if need_ask {
                        let label = command_label(&tool_call.name, &tool_call.arguments);
                        if ask_permission(tx.as_ref(), perms, &tool_call.name, label).await {
                            if let Some(key) = key {
                                rule_approved.insert(key);
                            }
                            None
                        } else if tx.is_none() && tool_call.name == "bash" {
                            Some(
                                "Ditolak: shell butuh izin. Jalankan dengan --permissions hurricane."
                                    .to_string(),
                            )
                        } else {
                            Some("Ditolak pengguna.".to_string())
                        }
                    } else {
                        None
                    }
                };

                let result = match denied {
                    Some(msg) => Ok(legus_tools::ToolResult {
                        success: false,
                        output: msg,
                    }),
                    None => run_blocking(|| {
                        tool_registry.execute(
                            &tool_call.name,
                            tool_call.arguments.clone(),
                            perms.free_paths(),
                        )
                    }),
                };

                // Setelah edit/write berhasil, tempelkan diagnostik bila server
                // LSP untuk bahasa berkas itu sudah berjalan di sesi ini.
                let result = match result {
                    Ok(mut r)
                        if r.success && matches!(tool_call.name.as_str(), "edit" | "write") =>
                    {
                        if let Some(path) =
                            tool_call.arguments.get("path").and_then(|v| v.as_str())
                        {
                            if let Some(lang) = legus_config::language_for_path(path) {
                                let mut clients = pool.lock().await;
                                if let Some(client) = clients.get_mut(lang) {
                                    let p = Path::new(path);
                                    if client.open_document(p, lang).await.is_ok() {
                                        let diags = client.diagnostics(p).await;
                                        if !diags.is_empty() {
                                            r.output.push_str("\nDiagnostik:\n");
                                            r.output.push_str(&diags.join("\n"));
                                        }
                                    }
                                }
                            }
                        }
                        Ok(r)
                    }
                    other => other,
                };

                let mut result_str = match result {
                    Ok(r) => r.output,
                    Err(e) => format!("Error: {e}"),
                };

                // Hook posttool: outputnya ditempel ke hasil tool.
                for hook in &hooks.posttool {
                    let (code, out) = run_hook(hook, &tool_call.name, &tool_call.arguments);
                    if !out.is_empty() {
                        let label = if code == 0 { "hook" } else { "hook gagal" };
                        result_str.push_str(&format!("\n[{label}] {out}"));
                    }
                }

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
            for hook in &hooks.stop {
                let (code, out) = run_hook(hook, "stop", &Value::Null);
                if code != 0 && !out.is_empty() {
                    if let Some(ref tx) = tx {
                        let _ = tx.send(UiEvent::Status(format!("hook stop: {out}")));
                    }
                }
            }
            return Ok((text.clone(), all_messages, total_usage));
        }

        break;
    }

    Err(anyhow::anyhow!(
        "Agent loop mencapai batas maksimum {} iterasi tanpa teks final",
        max_iterations
    ))
}

/// Perkiraan jumlah token: empat karakter per token.
pub fn estimate_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| {
            // Argumen tool call ikut dihitung: tulisan besar bisa memenuhi konteks.
            let args = m
                .tool_calls
                .as_ref()
                .and_then(|c| serde_json::to_string(c).ok())
                .map(|s| s.len())
                .unwrap_or(0);
            m.content.chars().count() + args
        })
        .sum::<usize>()
        / 4
}

/// Ringkas riwayat: bagian tengah diganti ringkasan, ekor dipertahankan.
/// Dipakai perintah `/compact`.
pub async fn compact_messages(
    provider_name: Option<&str>,
    registry: &ProviderRegistry,
    config: &AppConfig,
    messages: Vec<Message>,
) -> Result<Vec<Message>> {
    let provider = provider_name
        .and_then(|n| registry.get(n))
        .or_else(|| registry.default(config))
        .context("Tidak ada provider yang tersedia")?;

    let chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
    if chars < 200 {
        return Err(anyhow::anyhow!("riwayat terlalu pendek untuk diringkas"));
    }

    let keep_tail_chars = chars / 2;
    let Some((sys, middle, tail)) = split_for_compaction(&messages, keep_tail_chars) else {
        return Err(anyhow::anyhow!("riwayat terlalu pendek untuk diringkas"));
    };
    let summary = summarize(provider, &middle).await?;

    let mut next = sys;
    next.push(Message::user(&format!(
        "[Ringkasan percakapan sebelumnya]\n{summary}"
    )));
    next.extend(tail);
    Ok(next)
}

/// Bagi riwayat menjadi (awalan system, tengah, ekor).
///
/// Ekor dipertahankan apa adanya, tengah akan diganti ringkasan. Ekor tidak
/// boleh dimulai dengan pesan `tool` karena hasil tool tanpa pemanggilnya
/// ditolak provider.
fn split_for_compaction(
    messages: &[Message],
    keep_tail_chars: usize,
) -> Option<(Vec<Message>, Vec<Message>, Vec<Message>)> {
    let sys_end = messages
        .iter()
        .take_while(|m| m.role == "system")
        .count();
    let (sys, rest) = messages.split_at(sys_end);
    if rest.len() < 4 {
        return None;
    }

    // Ambil ekor dari belakang sampai batas karakter.
    let mut chars = 0usize;
    let mut idx = rest.len();
    while idx > 0 {
        let c = rest[idx - 1].content.chars().count();
        if chars + c > keep_tail_chars {
            break;
        }
        chars += c;
        idx -= 1;
    }

    while idx < rest.len() && rest[idx].role == "tool" {
        idx += 1;
    }
    if idx == 0 || idx >= rest.len() {
        return None;
    }

    let (middle, tail) = rest.split_at(idx);
    if middle.is_empty() {
        return None;
    }
    Some((sys.to_vec(), middle.to_vec(), tail.to_vec()))
}

/// Minta model meringkas potongan percakapan menjadi catatan kerja.
async fn summarize(provider: &dyn Provider, middle: &[Message]) -> Result<String> {
    let mut transcript = String::new();
    for m in middle {
        transcript.push_str(&m.role);
        transcript.push_str(": ");
        transcript.push_str(&ringkas(&m.content, 600));
        transcript.push_str("\n");
    }

    let prompt = format!(
        "Ringkas percakapan berikut menjadi catatan kerja: keputusan yang diambil, berkas yang disentuh, dan tugas yang belum selesai. Maksimal 12 baris.\n\n{transcript}"
    );

    let completion = provider
        .chat_complete(&[Message::user(&prompt)], &[], None)
        .await?;
    completion
        .text
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("ringkasan kosong"))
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
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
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
            None,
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

    #[test]
    fn test_estimate_tokens() {
        let msgs = vec![Message::user(&"a".repeat(400))];
        assert_eq!(estimate_tokens(&msgs), 100);
    }

    #[test]
    fn test_split_keeps_system_and_avoids_leading_tool() {
        let msgs = vec![
            Message::system("sys"),
            Message::user("awal"),
            Message::assistant("jawaban"),
            Message::tool("t1", "hasil"),
            Message::user("akhir"),
            Message::assistant("ok"),
        ];
        let (sys, middle, tail) = split_for_compaction(&msgs, 20).unwrap();
        assert_eq!(sys.len(), 1);
        assert!(!middle.is_empty());
        assert_ne!(tail.first().map(|m| m.role.as_str()), Some("tool"));
    }

    #[test]
    fn test_split_gives_up_on_short_history() {
        let msgs = vec![Message::system("sys"), Message::user("a")];
        assert!(split_for_compaction(&msgs, 100).is_none());
    }

    /// Provider yang menjawab permintaan ringkasan dan mencatatnya.
    struct SummaryProvider {
        saw_summary_prompt: Arc<AtomicUsize>,
        saw_summary_message: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for SummaryProvider {
        fn name(&self) -> &str {
            "summarymock"
        }
        async fn chat_complete(
            &self,
            messages: &[Message],
            _t: &[Tool],
            _d: Option<DeltaFn<'_>>,
        ) -> Result<Completion> {
            if messages.len() == 1 && messages[0].content.contains("Ringkas percakapan") {
                self.saw_summary_prompt.fetch_add(1, Ordering::SeqCst);
                return Ok(Completion {
                    text: Some("RINGKASAN KERJA".to_string()),
                    tool_calls: None,
                    usage: None,
                });
            }
            if messages
                .iter()
                .any(|m| m.content.contains("[Ringkasan percakapan sebelumnya]"))
            {
                self.saw_summary_message.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Completion {
                text: Some("done".to_string()),
                tool_calls: None,
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn test_context_is_compacted_before_request() {
        let summary_prompts = Arc::new(AtomicUsize::new(0));
        let summary_seen = Arc::new(AtomicUsize::new(0));
        let registry = ProviderRegistry::from_providers(vec![Box::new(SummaryProvider {
            saw_summary_prompt: summary_prompts.clone(),
            saw_summary_message: summary_seen.clone(),
        })]);

        // Batas 4000 token (minimum), ambang 10% = 400 token = 1600 karakter.
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
            max_context_tokens: Some(4_000),
            compact_at_percent: Some(10),
            lsp: std::collections::HashMap::new(),
        };
        let tools = default_tool_registry();
        let long = "kata ".repeat(120); // ~600 karakter
        let history = vec![
            Message::user(&long),
            Message::assistant(&long),
            Message::user(&long),
            Message::assistant(&long),
        ];

        let (text, all, _) = run_agent(
            "lanjut",
            Some("summarymock"),
            &registry,
            &config,
            history,
            &tools,
            None,
            PermissionMode::Breeze,
            AgentMode::Build,
            None,
            0,
        )
        .await
        .unwrap();

        assert_eq!(text, "done");
        assert_eq!(summary_prompts.load(Ordering::SeqCst), 1, "ringkasan harus dipanggil");
        assert_eq!(summary_seen.load(Ordering::SeqCst), 1, "pesan ringkasan harus terkirim");
        assert!(all.iter().any(|m| m.content.contains("RINGKASAN KERJA")));
    }

    #[tokio::test]
    async fn test_subagent_returns_result_to_parent() {
        let registry = ProviderRegistry::from_providers(vec![Box::new(TaskProvider)]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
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
            None,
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
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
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
            None,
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
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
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
            None,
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
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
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
            None,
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
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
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
            None,
            0,
        )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("batas maksimum 3"));
    }

    #[test]
    fn test_project_rules_reads_hierarchy_and_imports() {
        let base = std::env::temp_dir().join(format!("legus_rules_{}", std::process::id()));
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(base.join("AGENTS.md"), "aturan akar").unwrap();
        std::fs::write(sub.join("AGENTS.md"), "aturan sub\n@import extra.md").unwrap();
        std::fs::write(sub.join("extra.md"), "aturan import").unwrap();

        let out = project_rules_from(&sub, None);
        assert!(out.contains("aturan akar"));
        assert!(out.contains("aturan sub"));
        assert!(out.contains("aturan import"), "@import dibaca");
        assert!(
            out.find("aturan akar").unwrap() < out.find("aturan sub").unwrap(),
            "aturan paling dekat ditulis terakhir"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn test_compact_messages_replaces_middle_with_summary() {
        struct Summarizer;
        #[async_trait]
        impl Provider for Summarizer {
            fn name(&self) -> &str {
                "sum"
            }
            async fn chat_complete(
                &self,
                _m: &[Message],
                _t: &[Tool],
                _d: Option<DeltaFn<'_>>,
            ) -> Result<Completion> {
                Ok(Completion {
                    text: Some("ringkasan kerja".to_string()),
                    tool_calls: None,
                    usage: None,
                })
            }
        }

        let registry = ProviderRegistry::from_providers(vec![Box::new(Summarizer)]);
        let config = AppConfig {
            providers: std::collections::HashMap::new(),
            default_provider: None,
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
        };

        let mut messages = vec![Message::system("aturan")];
        for i in 0..12 {
            messages.push(Message::user(&format!(
                "pertanyaan {i} dengan teks cukup panjang"
            )));
            messages.push(Message::assistant(
                "jawaban yang juga cukup panjang untuk diuji",
            ));
        }

        let out = compact_messages(Some("sum"), &registry, &config, messages)
            .await
            .unwrap();
        assert!(out
            .iter()
            .any(|m| m.content.contains("Ringkasan percakapan sebelumnya")));
        assert!(out.iter().any(|m| m.content.contains("ringkasan kerja")));
        assert!(out.len() < 20, "riwayat harus menyusut");
    }

    #[test]
    fn test_url_allowed_rejects_local_and_private() {
        assert!(url_allowed("https://example.com/a"));
        assert!(!url_allowed("http://localhost:3000"));
        assert!(!url_allowed("http://127.0.0.1/x"));
        assert!(!url_allowed("http://192.168.1.2/x"));
        assert!(!url_allowed("http://10.0.0.5/"));
        assert!(!url_allowed("ftp://example.com"));
        assert!(!url_allowed("file:///etc/passwd"));
    }

    #[test]
    fn test_run_hook_exit_codes() {
        let (code, _) = run_hook("exit 2", "bash", &Value::Null);
        assert_eq!(code, 2, "hook menolak lewat exit code 2");
        let (code, _) = run_hook("exit 0", "bash", &Value::Null);
        assert_eq!(code, 0);
    }
}
