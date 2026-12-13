use anyhow::{Context, Result};
use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use legus_config::{ProviderConfig, ProviderType};

/// Pesan dalam percakapan LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    pub content: String,
}

impl Message {
    pub fn user(content: &str) -> Self {
        Self {
            role: "user".to_string(),
            content: content.to_string(),
        }
    }

    pub fn system(content: &str) -> Self {
        Self {
            role: "system".to_string(),
            content: content.to_string(),
        }
    }

    pub fn assistant(content: &str) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.to_string(),
        }
    }

    pub fn tool(tool_call_id: &str, content: &str) -> Self {
        Self {
            role: "tool".to_string(),
            content: format!("[{}] {}", tool_call_id, content),
        }
    }
}

/// Hasil completion dari provider LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Completion {
    pub text: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// Pemanggilan tool yang diminta oleh model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Definisi tool yang diketahui model (format OpenAI/Groq).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    pub r#type: String,
    pub function: ToolFunction,
}

/// Bagian function dari sebuah tool definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Trait abstraksi untuk semua provider LLM.
#[async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    async fn chat_complete(
        &self,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<Completion>;
}

/// Adapter untuk provider yang kompatibel dengan OpenAI API (OpenAI, OpenRouter, Ollama, dll.).
pub struct OpenAICompatibleProvider {
    name: String,
    base_url: String,
    api_key: Option<String>,
    model: String,
    client: Client,
}

impl OpenAICompatibleProvider {
    pub fn new(config: &ProviderConfig, name: &str) -> Result<Self> {
        let base_url = config
            .base_url
            .as_ref()
            .context("base_url diperlukan untuk provider OpenAI-compatible")?
            .clone();
        let model = config.model.clone();
        let client = Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .context("Gagal membangun HTTP client")?;

        Ok(Self {
            name: name.to_string(),
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: config.api_key.clone(),
            model,
            client,
        })
    }

    async fn post_chat(&self, body: Value) -> Result<Value> {
        let url = format!("{}/chat/completions", self.base_url);
        let mut req = self.client.post(&url).json(&body);

        if let Some(ref key) = self.api_key {
            req = req.bearer_auth(key);
        }

        let resp = tokio::time::timeout(Duration::from_secs(60), req.send())
            .await
            .context("Waktu habis saat mengirim permintaan ke provider")?
            .context("Gagal mengirim permintaan ke provider")?;
        let status = resp.status();
        let text = resp.text().await.context("Gagal membaca respons provider")?;

        if !status.is_success() {
            return Err(anyhow::anyhow!(
                "Provider {} mengembalikan status {}: {}",
                self.name,
                status,
                text
            ));
        }

        serde_json::from_str::<Value>(&text).context("Gagal menguraikan respons JSON dari provider")
    }
}

#[async_trait]
impl Provider for OpenAICompatibleProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn chat_complete(
        &self,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<Completion> {
        let msgs: Vec<Value> = messages
            .iter()
            .map(|m| {
                serde_json::json!({
                    "role": m.role,
                    "content": m.content,
                })
            })
            .collect();

        let mut body = serde_json::json!({
            "model": self.model,
            "messages": msgs,
            "temperature": 0.7,
        });

        if !tools.is_empty() {
            body.as_object_mut().unwrap().insert(
                "tools".to_string(),
                serde_json::to_value(tools).context("Gagal serialisasi tools")?,
            );
            body.as_object_mut().unwrap().insert(
                "tool_choice".to_string(),
                Value::String("auto".to_string()),
            );
        }

        let value = self.post_chat(body).await?;
        let choices = value
            .get("choices")
            .and_then(|c| c.as_array())
            .context("Respons tidak memiliki 'choices'")?;

        if let Some(first) = choices.first() {
            let message = first
                .get("message")
                .context("Pilihan tidak memiliki 'message'")?;

            let text = message.get("content").and_then(|c| c.as_str()).map(|s| s.to_string());

            let tool_calls = message.get("tool_calls").and_then(|tc| tc.as_array()).map(|arr| {
                arr.iter()
                    .filter_map(|tc| {
                        let id = tc.get("id")?.as_str()?.to_string();
                        let name = tc.get("function")?.get("name")?.as_str()?.to_string();
                        let arguments = tc.get("function")?.get("arguments").cloned()?;
                        Some(ToolCall { id, name, arguments })
                    })
                    .collect()
            });

            Ok(Completion { text, tool_calls })
        } else {
            Err(anyhow::anyhow!("Tidak ada pilihan dalam respons provider"))
        }
    }
}

/// Registry yang menyediakan provider berdasarkan nama.
#[derive(Clone)]
pub struct ProviderRegistry {
    providers: std::sync::Arc<Vec<Box<dyn Provider>>>,
}

impl ProviderRegistry {
    pub fn from_config(config: &legus_config::AppConfig) -> Result<Self> {
        let mut providers: Vec<Box<dyn Provider>> = Vec::new();

        for (name, cfg) in &config.providers {
            match cfg.r#type {
                ProviderType::OpenAICompatible => {
                    let provider: Box<dyn Provider> =
                        Box::new(OpenAICompatibleProvider::new(cfg, name)?);
                    providers.push(provider);
                }
            }
        }

        Ok(Self {
            providers: std::sync::Arc::new(providers),
        })
    }

    pub fn get(&self, name: &str) -> Option<&dyn Provider> {
        self.providers.iter().find(|p| p.name() == name).map(|p| p.as_ref())
    }

    pub fn default(&self, config: &legus_config::AppConfig) -> Option<&dyn Provider> {
        let name = config.default_provider_name()?;
        self.get(name)
    }
}
