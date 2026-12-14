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
        std::time::Duration::from_secs(self.timeout_secs.unwrap_or(60))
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
}


impl Default for AppConfig {
    fn default() -> Self {
        Self {
            providers: HashMap::new(),
            default_provider: None,
            max_iterations: None,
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
        let json = serde_json::to_string_pretty(self).context("Gagal serialisasi konfigurasi")?;
        let tmp = path.with_extension("json.tmp");

        std::fs::write(&tmp, &json).with_context(|| format!("Gagal menulis {tmp:?}"))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }

        // `rename` tidak menimpa berkas yang sudah ada di Windows.
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(path);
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
        self.max_iterations.unwrap_or(10)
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
        };

        assert_eq!(config.default_provider_name(), Some("ollama"));

        // Tanpa default_provider, harus return salah satu provider yang ada
        let config_no_default = AppConfig {
            providers: config.providers.clone(),
            default_provider: None,
            max_iterations: None,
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
        };
        assert!(config.provider("test").is_some());
        assert!(config.provider("nonexistent").is_none());
    }
}
