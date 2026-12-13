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
    /// Diisi untuk pesan dengan role "tool" agar provider dapat
    /// mencocokkan hasil tool dengan pemanggilannya.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tool_call_id: Option<String>,
    /// Diisi pada pesan assistant yang meminta tool call.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub tool_calls: Option<Vec<ToolCall>>,
}

impl Message {
    pub fn user(content: &str) -> Self {
        Self {
            role: "user".to_string(),
            content: content.to_string(),
            tool_call_id: None,
            tool_calls: None,
        }
    }

    pub fn system(content: &str) -> Self {
        Self {
            role: "system".to_string(),
            content: content.to_string(),
            tool_call_id: None,
            tool_calls: None,
        }
    }

    pub fn assistant(content: &str) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.to_string(),
            tool_call_id: None,
            tool_calls: None,
        }
    }

    pub fn tool(tool_call_id: &str, content: &str) -> Self {
        Self {
            role: "tool".to_string(),
            content: content.to_string(),
            tool_call_id: Some(tool_call_id.to_string()),
            tool_calls: None,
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
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Argumen sudah diparse menjadi objek JSON agar tool handler bisa membacanya.
    pub arguments: Value,
}

impl Serialize for ToolCall {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        // Format wire OpenAI: arguments harus berupa string JSON.
        let args = if self.arguments.is_string() {
            self.arguments.as_str().unwrap_or("{}").to_string()
        } else {
            self.arguments.to_string()
        };
        let mut st = s.serialize_struct("ToolCall", 3)?;
        st.serialize_field("id", &self.id)?;
        st.serialize_field("type", "function")?;
        st.serialize_field(
            "function",
            &serde_json::json!({ "name": self.name, "arguments": args }),
        )?;
        st.end()
    }
}

impl<'de> Deserialize<'de> for ToolCall {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        let id = v.get("id").and_then(|x| x.as_str()).unwrap_or_default().to_string();
        let func = v.get("function");
        let name = func
            .and_then(|f| f.get("name"))
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();
        // arguments datang sebagai string JSON; parse agar menjadi objek.
        let raw = func.and_then(|f| f.get("arguments")).cloned().unwrap_or(Value::Null);
        let arguments = match raw {
            Value::String(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
            other => other,
        };
        Ok(ToolCall { id, name, arguments })
    }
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
                let mut obj = serde_json::json!({
                    "role": m.role,
                    "content": m.content,
                });
                if let Some(ref id) = m.tool_call_id {
                    obj.as_object_mut()
                        .unwrap()
                        .insert("tool_call_id".to_string(), Value::String(id.clone()));
                }
                if let Some(ref calls) = m.tool_calls {
                    obj.as_object_mut().unwrap().insert(
                        "tool_calls".to_string(),
                        serde_json::to_value(calls).unwrap_or(Value::Null),
                    );
                }
                obj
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

            let tool_calls: Option<Vec<ToolCall>> = message
                .get("tool_calls")
                .and_then(|tc| tc.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|tc| serde_json::from_value::<ToolCall>(tc.clone()).ok())
                        .collect()
                })
                .filter(|v: &Vec<ToolCall>| !v.is_empty());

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
