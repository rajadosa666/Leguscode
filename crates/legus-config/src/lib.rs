use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Tipe provider LLM yang didukung.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ProviderType {
    /// Provider kompatibel OpenAI API (OpenAI, OpenRouter, Ollama, dll.)
    OpenAICompatible,
}

/// Konfigurasi provider LLM tunggal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub r#type: ProviderType,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: String,
    pub default_headers: Option<HashMap<String, String>>,
}

/// Konfigurasi keseluruhan Legus, dibaca dari berkas JSON dan/atau environment variable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub providers: HashMap<String, ProviderConfig>,
    pub default_provider: Option<String>,
    pub default_model: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            providers: HashMap::new(),
            default_provider: None,
            default_model: None,
        }
    }
}

impl AppConfig {
    /// Muat konfigurasi dari berkas `legus.json` di direktori kerja, jika ada.
    pub fn load() -> Result<Self> {
        let config_path = PathBuf::from("legus.json");
        if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)
                .with_context(|| format!("Gagal membaca berkas konfigurasi {:?}", config_path))?;
            let config: AppConfig = serde_json::from_str(&content)
                .with_context(|| format!("Gagal menguraikan berkas konfigurasi {:?}", config_path))?;
            Ok(config)
        } else {
            Ok(Self::default())
        }
    }

    /// Dapatkan konfigurasi provider dengan nama tertentu.
    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.providers.get(name)
    }

    /// Dapatkan provider default atau pertama yang tersedia.
    pub fn default_provider_name(&self) -> Option<&str> {
        self.default_provider
            .as_deref()
            .or_else(|| self.providers.keys().next().map(|s| s.as_str()))
    }

    /// Dapatkan model default untuk provider tertentu.
    pub fn default_model_for(&self, provider_name: &str) -> Option<&str> {
        self.default_model
            .as_deref()
            .or_else(|| Some(self.provider(provider_name)?.model.as_str()))
    }
}
