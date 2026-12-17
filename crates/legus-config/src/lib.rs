use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Tipe provider LLM yang didukung.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ProviderType {
    /// Provider kompatibel OpenAI API (OpenAI, OpenRouter, Groq, Ollama, NVIDIA, dll.)
    OpenAICompatible,
    /// Anthropic Messages API (Claude).
    Anthropic,
}

/// Konfigurasi provider LLM tunggal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub r#type: ProviderType,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: String,
    /// Batas waktu satu permintaan HTTP dalam detik. Default 60.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Harga token masuk dalam USD per 1 juta token. Opsional.
    #[serde(default)]
    pub price_in: Option<f64>,
    /// Harga token keluar dalam USD per 1 juta token. Opsional.
    #[serde(default)]
    pub price_out: Option<f64>,
}

impl ProviderConfig {
    /// Timeout efektif untuk provider ini.
    pub fn timeout(&self) -> std::time::Duration {
        // 0 berarti "selalu habis", bukan "tanpa batas".
        let secs = self.timeout_secs.filter(|v| *v > 0).unwrap_or(60);
        std::time::Duration::from_secs(secs)
    }
}

/// Konfigurasi satu server LSP berdasarkan nama bahasa.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// Bahasa dari ekstensi berkas, dipakai untuk memilih server LSP.
pub fn language_for_path(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "tsx" | "js" | "jsx" => Some("typescript"),
        "py" => Some("python"),
        _ => None,
    }
}

/// Satu server MCP: stdio (command) atau HTTP (url).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Perintah untuk transport stdio.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// URL endpoint Streamable HTTP; bila diisi, command diabaikan.
    #[serde(default)]
    pub url: Option<String>,
    /// Header HTTP tambahan (mis. Authorization).
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

/// Muat daftar server MCP dari `legus.json` bagian `mcp.servers`.
///
/// Dibaca terpisah supaya struct AppConfig tidak perlu diubah (dan tidak
/// memaksa setiap literal di pengujian ikut berubah).
pub fn load_mcp_servers() -> Result<HashMap<String, McpServerConfig>> {
    #[derive(Deserialize)]
    struct Wrapper {
        #[serde(default)]
        servers: HashMap<String, McpServerConfig>,
    }
    #[derive(Deserialize)]
    struct Root {
        mcp: Option<Wrapper>,
    }

    let path = PathBuf::from(CONFIG_FILE);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("Gagal membaca {path:?}"))?;
    let root: Root = serde_json::from_str(&text)
        .with_context(|| format!("Gagal menguraikan {path:?}"))?;
    Ok(root.mcp.map(|m| m.servers).unwrap_or_default())
}

/// Tindakan untuk satu aturan izin di `legus.json` bagian `permission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    Allow,
    Ask,
    Deny,
}

/// Muat aturan izin dari `legus.json` bagian `permission`.
///
/// Kunci berupa nama tool (`bash`, `write`, `git`, `mcp:server`) atau
/// `tool:pola` untuk mencocokkan argumen, mis. `bash:git *`.
pub fn load_permission_rules() -> Result<HashMap<String, RuleAction>> {
    #[derive(Deserialize)]
    struct Root {
        #[serde(default)]
        permission: HashMap<String, RuleAction>,
    }

    let path = PathBuf::from(CONFIG_FILE);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("Gagal membaca {path:?}"))?;
    let root: Root = serde_json::from_str(&text)
        .with_context(|| format!("Gagal menguraikan {path:?} bagian permission"))?;
    Ok(root.permission)
}

/// Cocokkan pola dengan `*` dan `?`; cukup untuk pola perintah shell.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Aturan yang berlaku untuk satu panggilan tool.
///
/// Pola `tool:...` diperiksa lebih dulu (paling panjang menang), lalu kunci
/// nama tool. Nilai kedua adalah kunci untuk mengingat izin di satu sesi.
pub fn decide_rule<'a>(
    rules: &'a HashMap<String, RuleAction>,
    tool: &str,
    detail: &str,
) -> Option<(RuleAction, &'a str)> {
    let mut keys: Vec<&String> = rules.keys().collect();
    keys.sort_by(|a, b| b.len().cmp(&a.len()));

    for key in keys {
        if let Some(pattern) = key.strip_prefix(tool).and_then(|r| r.strip_prefix(':')) {
            if wildcard_match(pattern, detail) {
                if let Some(action) = rules.get(key) {
                    return Some((*action, key.as_str()));
                }
            }
        }
    }
    rules
        .get_key_value(tool)
        .map(|(key, action)| (*action, key.as_str()))
}

/// Satu perintah khusus dari `.legus/commands/<nama>.md`.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomCommand {
    /// Nama perintah, termasuk garis miring awal.
    pub name: String,
    pub description: String,
    /// Isi berkas: teks prompt yang dijalankan.
    pub body: String,
}

/// Muat perintah khusus dari `.legus/commands/*.md` di direktori kerja.
pub fn load_custom_commands() -> Vec<CustomCommand> {
    load_custom_commands_from(std::path::Path::new(".legus/commands"))
}

/// Versi dengan folder eksplisit (dipakai pengujian).
pub fn load_custom_commands_from(dir: &std::path::Path) -> Vec<CustomCommand> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        if body.trim().is_empty() {
            continue;
        }
        let description = body
            .lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("perintah khusus")
            .to_string();
        out.push(CustomCommand {
            name: format!("/{stem}"),
            description,
            body,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Perintah shell yang dijalankan pada titik tertentu agent loop.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Hooks {
    /// Sebelum tool; exit code 2 menolak panggilan.
    #[serde(default)]
    pub pretool: Vec<String>,
    /// Setelah tool; outputnya ditempel ke hasil tool.
    #[serde(default)]
    pub posttool: Vec<String>,
    /// Setelah agen selesai menjawab.
    #[serde(default)]
    pub stop: Vec<String>,
}

/// Muat `hooks` dari `legus.json`.
pub fn load_hooks() -> Hooks {
    load_hooks_from(std::path::Path::new(CONFIG_FILE))
}

/// Versi dengan jalur eksplisit (dipakai pengujian).
pub fn load_hooks_from(path: &std::path::Path) -> Hooks {
    #[derive(Deserialize)]
    struct Root {
        #[serde(default)]
        hooks: Hooks,
    }

    let Ok(text) = std::fs::read_to_string(path) else {
        return Hooks::default();
    };
    match serde_json::from_str::<Root>(&text) {
        Ok(root) => root.hooks,
        Err(_) => Hooks::default(),
    }
}

/// Konfigurasi keseluruhan Legus, dibaca dari berkas JSON dan/atau environment variable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub providers: HashMap<String, ProviderConfig>,
    pub default_provider: Option<String>,
    /// Batas iterasi agent loop. Default 10.
    #[serde(default)]
    pub max_iterations: Option<usize>,
    /// Perkiraan batas konteks model dalam token. Default 100000.
    #[serde(default)]
    pub max_context_tokens: Option<usize>,
    /// Persen batas konteks saat riwayat diringkas. Default 80.
    #[serde(default)]
    pub compact_at_percent: Option<u8>,
    /// Server LSP per bahasa: `{ "rust": { "command": "rust-analyzer" } }`.
    #[serde(default)]
    pub lsp: HashMap<String, LspServerConfig>,
}


impl Default for AppConfig {
    fn default() -> Self {
        Self {
            providers: HashMap::new(),
            default_provider: None,
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: HashMap::new(),
        }
    }
}

/// Nama berkas konfigurasi di direktori kerja.
pub const CONFIG_FILE: &str = "legus.json";

impl AppConfig {
    /// Muat konfigurasi dari berkas `legus.json` di direktori kerja, jika ada.
    pub fn load() -> Result<Self> {
        Self::load_from(&PathBuf::from(CONFIG_FILE))
    }

    /// Muat dari jalur tertentu (dipakai pengujian).
    pub fn load_from(path: &PathBuf) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Gagal membaca berkas konfigurasi {path:?}"))?;
        serde_json::from_str(&content)
            .with_context(|| format!("Gagal menguraikan berkas konfigurasi {path:?}"))
    }

    /// Tulis konfigurasi ke `legus.json` secara atomik.
    ///
    /// Ditulis ke berkas sementara lalu diganti, supaya konfigurasi lama tidak
    /// rusak bila proses berhenti di tengah penulisan. Berkas berisi API key,
    /// jadi izinnya dibatasi 0600.
    pub fn save(&self) -> Result<()> {
        self.save_to(&PathBuf::from(CONFIG_FILE))
    }

    /// Simpan ke jalur tertentu (dipakai pengujian).
    pub fn save_to(&self, path: &PathBuf) -> Result<()> {
        // Pertahankan key yang tidak dikenal struct ini (mis. `mcp` dari versi
        // lain), supaya satu simpan dari TUI tidak menghapusnya.
        let mut merged: serde_json::Map<String, serde_json::Value> =
            match std::fs::read_to_string(path)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            {
                Some(serde_json::Value::Object(map)) => map,
                _ => serde_json::Map::new(),
            };
        if let serde_json::Value::Object(new) =
            serde_json::to_value(self).context("Gagal serialisasi konfigurasi")?
        {
            for (k, v) in new {
                merged.insert(k, v);
            }
        }

        let json = serde_json::to_string_pretty(&serde_json::Value::Object(merged))
            .context("Gagal serialisasi konfigurasi")?;
        // Nama unik agar dua instance tidak saling menimpa berkas sementara.
        let file = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let tmp = path.with_file_name(format!("{file}.{}.tmp", std::process::id()));

        std::fs::write(&tmp, &json).with_context(|| format!("Gagal menulis {tmp:?}"))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }

        #[cfg(windows)]
        {
            // `rename` tidak menimpa berkas yang sudah ada di Windows.
            if std::fs::rename(&tmp, path).is_err() {
                let _ = std::fs::remove_file(path);
                std::fs::rename(&tmp, path).with_context(|| format!("Gagal mengganti {path:?}"))?;
            }
        }
        #[cfg(not(windows))]
        {
            std::fs::rename(&tmp, path).with_context(|| format!("Gagal mengganti {path:?}"))?;
        }
        Ok(())
    }

    /// Dapatkan konfigurasi provider dengan nama tertentu.
    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.providers.get(name)
    }

    /// Batas iterasi agent loop yang berlaku.
    pub fn max_iterations(&self) -> usize {
        self.max_iterations.unwrap_or(10).max(1)
    }

    /// Batas konteks yang berlaku, dalam token.
    pub fn max_context_tokens(&self) -> usize {
        self.max_context_tokens.unwrap_or(100_000).max(4_000)
    }

    /// Ambang ringkasan dalam token (persen dari batas konteks).
    pub fn compact_at_tokens(&self) -> usize {
        let pct = self.compact_at_percent.unwrap_or(80).clamp(10, 95) as usize;
        self.max_context_tokens() * pct / 100
    }

    /// Dapatkan provider default atau pertama yang tersedia.
    pub fn default_provider_name(&self) -> Option<&str> {
        self.default_provider
            .as_deref()
            .or_else(|| self.providers.keys().next().map(|s| s.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_save_and_load_roundtrip() {
        let path = PathBuf::from("cfg_roundtrip_test.json");
        let _ = std::fs::remove_file(&path);

        let mut providers = HashMap::new();
        providers.insert(
            "groq".to_string(),
            ProviderConfig {
                r#type: ProviderType::OpenAICompatible,
                base_url: Some("https://api.groq.com/openai/v1".to_string()),
                api_key: Some("gsk_test".to_string()),
                model: "openai/gpt-oss-120b".to_string(),
                timeout_secs: Some(30),
                price_in: None,
                price_out: None,
            },
        );
        let cfg = AppConfig {
            providers,
            default_provider: Some("groq".to_string()),
            max_iterations: Some(7),
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: HashMap::new(),
        };
        cfg.save_to(&path).unwrap();

        let back = AppConfig::load_from(&path).unwrap();
        assert_eq!(back.default_provider.as_deref(), Some("groq"));
        assert_eq!(back.max_iterations(), 7);
        let p = back.provider("groq").unwrap();
        assert_eq!(p.model, "openai/gpt-oss-120b");
        assert_eq!(p.timeout_secs, Some(30));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_save_preserves_unknown_keys() {
        let path = PathBuf::from("cfg_unknown_key_test.json");
        std::fs::write(&path, r#"{"mcp":{"servers":{}},"default_provider":"groq"}"#).unwrap();

        let cfg = AppConfig {
            providers: HashMap::new(),
            default_provider: Some("groq".to_string()),
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: HashMap::new(),
        };
        cfg.save_to(&path).unwrap();

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw.get("mcp").is_some(), "key mcp harus dipertahankan");
        assert_eq!(raw["default_provider"], "groq");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_odd_values_are_clamped() {
        let mut cfg = AppConfig::default();
        cfg.max_iterations = Some(0);
        assert_eq!(cfg.max_iterations(), 1);

        let provider = ProviderConfig {
            r#type: ProviderType::OpenAICompatible,
            base_url: None,
            api_key: None,
            model: "m".to_string(),
            timeout_secs: Some(0),
            price_in: None,
            price_out: None,
        };
        assert_eq!(provider.timeout().as_secs(), 60);
    }

    #[test]
    fn test_compact_threshold_defaults_to_80_percent() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.max_context_tokens(), 100_000);
        assert_eq!(cfg.compact_at_tokens(), 80_000);
    }

    #[test]
    fn test_compact_threshold_is_clamped() {
        let cfg = AppConfig {
            providers: HashMap::new(),
            default_provider: None,
            max_iterations: None,
            max_context_tokens: Some(10_000),
            compact_at_percent: Some(99),
            lsp: HashMap::new(),
        };
        // 99% dijepit ke 95%.
        assert_eq!(cfg.compact_at_tokens(), 9_500);
    }

    #[test]
    fn test_language_from_extension() {
        assert_eq!(language_for_path("src/main.rs"), Some("rust"));
        assert_eq!(language_for_path("web/app.tsx"), Some("typescript"));
        assert_eq!(language_for_path("notes.txt"), None);
    }

    #[test]
    fn test_default_config_when_no_file() {
        // Tidak ada legus.json di direktori test, harus mengembalikan default
        let config = AppConfig::load().unwrap();
        assert!(config.providers.is_empty());
        assert_eq!(config.default_provider_name(), None);
    }

    #[test]
    fn test_default_provider_name_with_providers() {
        let mut providers = HashMap::new();
        providers.insert(
            "ollama".to_string(),
            ProviderConfig {
                r#type: ProviderType::OpenAICompatible,
                base_url: Some("http://localhost:11434/v1".to_string()),
                api_key: Some("ollama".to_string()),
                model: "qwen2.5:7b".to_string(),
                timeout_secs: None,
                price_in: None,
                price_out: None,
            },
        );
        providers.insert(
            "openai".to_string(),
            ProviderConfig {
                r#type: ProviderType::OpenAICompatible,
                base_url: Some("https://api.openai.com/v1".to_string()),
                api_key: Some("sk-...".to_string()),
                model: "gpt-4o-mini".to_string(),
                timeout_secs: None,
                price_in: None,
                price_out: None,
            },
        );

        let config = AppConfig {
            providers,
            default_provider: Some("ollama".to_string()),
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: HashMap::new(),
        };

        assert_eq!(config.default_provider_name(), Some("ollama"));

        // Tanpa default_provider, harus return salah satu provider yang ada
        let config_no_default = AppConfig {
            providers: config.providers.clone(),
            default_provider: None,
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: HashMap::new(),
        };
        let first = config_no_default.default_provider_name();
        assert!(first.is_some());
        assert!(config.providers.keys().any(|k| k == first.unwrap()));
    }

    #[test]
    fn test_provider_lookup() {
        let mut providers = HashMap::new();
        providers.insert(
            "test".to_string(),
            ProviderConfig {
                r#type: ProviderType::OpenAICompatible,
                base_url: None,
                api_key: None,
                model: "test-model".to_string(),
                timeout_secs: None,
                price_in: None,
                price_out: None,
            },
        );
        let config = AppConfig {
            providers,
            default_provider: None,
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: HashMap::new(),
        };
        assert!(config.provider("test").is_some());
        assert!(config.provider("nonexistent").is_none());
    }

    #[test]
    fn test_permission_rule_precedence() {
        let mut rules = HashMap::new();
        rules.insert("bash".to_string(), RuleAction::Ask);
        rules.insert("bash:git *".to_string(), RuleAction::Allow);
        rules.insert("read".to_string(), RuleAction::Deny);

        assert_eq!(
            decide_rule(&rules, "bash", "git status"),
            Some((RuleAction::Allow, "bash:git *"))
        );
        assert_eq!(
            decide_rule(&rules, "bash", "rm -rf /"),
            Some((RuleAction::Ask, "bash"))
        );
        assert_eq!(
            decide_rule(&rules, "read", "src/main.rs"),
            Some((RuleAction::Deny, "read"))
        );
        assert_eq!(decide_rule(&rules, "write", "x"), None);
    }

    #[test]
    fn test_wildcard_match() {
        assert!(wildcard_match("git *", "git commit -m x"));
        assert!(wildcard_match("*", "apa saja"));
        assert!(wildcard_match("n?m test", "npm test"));
        assert!(!wildcard_match("git *", "npm test"));
    }

    #[test]
    fn test_mcp_rule_key() {
        let mut rules = HashMap::new();
        rules.insert("mcp:context7".to_string(), RuleAction::Allow);
        assert_eq!(
            decide_rule(&rules, "mcp:context7", ""),
            Some((RuleAction::Allow, "mcp:context7"))
        );
    }

    #[test]
    fn test_load_hooks() {
        let path = std::env::temp_dir().join(format!("legus_hooks_{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{"hooks":{"pretool":["exit 2"],"stop":["echo selesai"]}}"#,
        )
        .unwrap();

        let hooks = load_hooks_from(&path);
        assert_eq!(hooks.pretool, vec!["exit 2".to_string()]);
        assert!(hooks.posttool.is_empty());
        assert_eq!(hooks.stop.len(), 1);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_load_custom_commands() {
        let dir = std::env::temp_dir().join(format!("legus_cmd_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("review.md"), "# Review\nPeriksa diff terakhir.\n").unwrap();
        std::fs::write(dir.join("note.txt"), "abaikan").unwrap();
        std::fs::write(dir.join("kosong.md"), "   \n").unwrap();

        let list = load_custom_commands_from(&dir);
        assert_eq!(list.len(), 1, "hanya .md yang berisi");
        assert_eq!(list[0].name, "/review");
        assert_eq!(list[0].description, "Periksa diff terakhir.");
        assert!(list[0].body.contains("Review"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
