use anyhow::{Context, Result};
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use legus_config::{ProviderConfig, ProviderType};

/// Callback untuk potongan teks saat streaming. Dipanggil per delta dari provider.
pub type DeltaFn<'a> = &'a (dyn Fn(String) + Send + Sync);

/// Jumlah percobaan maksimum saat provider membalas error sementara.
const MAX_ATTEMPTS: u32 = 3;

/// Jeda sebelum percobaan ulang: 500ms, lalu 1s.
fn backoff_delay(attempt: u32) -> Duration {
    Duration::from_millis(500 * 2u64.pow(attempt.saturating_sub(1)))
}

/// Jeda retry: hormati `Retry-After` bila ada, dengan batas atas 30 detik.
fn retry_delay(attempt: u32, resp: &reqwest::Response) -> Duration {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|s| Duration::from_secs(s.min(30)))
        .unwrap_or_else(|| backoff_delay(attempt))
}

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

/// Pemakaian token untuk satu panggilan, beserta perkiraan biaya.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Perkiraan biaya dalam USD, 0 bila harga tidak dikonfigurasi.
    pub cost_usd: f64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.prompt_tokens + self.completion_tokens
    }

    pub fn add(&mut self, other: &Usage) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.cost_usd += other.cost_usd;
    }
}

/// Hasil completion dari provider LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Completion {
    pub text: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub usage: Option<Usage>,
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
    /// Kirim percakapan dan dapatkan completion.
    ///
    /// Bila `on_delta` diberikan, provider yang mendukung streaming akan
    /// memanggilnya untuk tiap potongan teks selama respons berjalan.
    async fn chat_complete(
        &self,
        messages: &[Message],
        tools: &[Tool],
        on_delta: Option<DeltaFn<'_>>,
    ) -> Result<Completion>;
}

/// Hasil parsing satu event SSE.
fn sse_json(line: &str) -> Option<Value> {
    let data = line.strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    serde_json::from_str::<Value>(data).ok()
}

/// Akumulator tool call dari delta streaming (dikelompokkan per index).
#[derive(Default)]
struct ToolAcc {
    id: String,
    name: String,
    args: String,
}

/// Adapter untuk provider yang kompatibel dengan OpenAI API
/// (OpenAI, OpenRouter, Groq, Ollama, NVIDIA, dll.).
pub struct OpenAICompatibleProvider {
    name: String,
    base_url: String,
    api_key: Option<String>,
    model: String,
    client: Client,
    timeout: Duration,
}

impl OpenAICompatibleProvider {
    pub fn new(config: &ProviderConfig, name: &str) -> Result<Self> {
        let base_url = config
            .base_url
            .as_ref()
            .context("base_url diperlukan untuk provider OpenAI-compatible")?
            .clone();
        let timeout = config.timeout();
        let client = Client::builder()
            .timeout(timeout)
            .build()
            .context("Gagal membangun HTTP client")?;

        Ok(Self {
            name: name.to_string(),
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: config.api_key.clone(),
            model: config.model.clone(),
            client,
            timeout,
        })
    }

    fn build_body(&self, messages: &[Message], tools: &[Tool], stream: bool) -> Result<Value> {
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
        if stream {
            body.as_object_mut()
                .unwrap()
                .insert("stream".to_string(), Value::Bool(true));
            // Minta blok usage di akhir stream.
            body.as_object_mut().unwrap().insert(
                "stream_options".to_string(),
                serde_json::json!({ "include_usage": true }),
            );
        }
        Ok(body)
    }

    async fn send(&self, body: Value) -> Result<reqwest::Response> {
        let url = format!("{}/chat/completions", self.base_url);

        for attempt in 1..=MAX_ATTEMPTS {
            let mut req = self.client.post(&url).json(&body);
            if let Some(ref key) = self.api_key {
                req = req.bearer_auth(key);
            }
            let resp = tokio::time::timeout(self.timeout, req.send())
                .await
                .context("Waktu habis saat mengirim permintaan ke provider")?
                .context("Gagal mengirim permintaan ke provider")?;

            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }

            let delay = retry_delay(attempt, &resp);
            let text = resp.text().await.unwrap_or_default();
            let retryable = matches!(status.as_u16(), 408 | 409 | 429 | 500 | 502 | 503 | 504);
            if retryable && attempt < MAX_ATTEMPTS {
                tokio::time::sleep(delay).await;
                continue;
            }
            return Err(anyhow::anyhow!(
                "Provider {} mengembalikan status {}: {}",
                self.name,
                status,
                text
            ));
        }

        unreachable!("loop retry selalu mengembalikan hasil")
    }

    /// Jalur streaming: baca SSE, panggil callback per delta teks.
    async fn stream_chat(
        &self,
        messages: &[Message],
        tools: &[Tool],
        on_delta: DeltaFn<'_>,
    ) -> Result<Completion> {
        let body = self.build_body(messages, tools, true)?;
        let resp = self.send(body).await?;

        let mut text = String::new();
        let mut tool_accs: std::collections::BTreeMap<u64, ToolAcc> =
            std::collections::BTreeMap::new();
        let mut buf = String::new();
        let mut usage: Option<Usage> = None;
        let mut stream = resp.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("Gagal membaca stream dari provider")?;
            buf.push_str(&String::from_utf8_lossy(&chunk));

            // SSE memisahkan event dengan newline.
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                let Some(v) = sse_json(&line) else { continue };

                if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                    usage = Some(Usage {
                        prompt_tokens: u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                        completion_tokens: u
                            .get("completion_tokens")
                            .and_then(|x| x.as_u64())
                            .unwrap_or(0),
                        cost_usd: 0.0,
                    });
                }

                let delta = v
                    .get("choices")
                    .and_then(|c| c.as_array())
                    .and_then(|a| a.first())
                    .and_then(|c| c.get("delta"));
                let Some(delta) = delta else { continue };

                if let Some(piece) = delta.get("content").and_then(|c| c.as_str()) {
                    if !piece.is_empty() {
                        text.push_str(piece);
                        on_delta(piece.to_string());
                    }
                }

                if let Some(calls) = delta.get("tool_calls").and_then(|c| c.as_array()) {
                    for call in calls {
                        // Sebagian provider mengirim chunk lanjutan tanpa
                        // `index`; pakai entri terakhir agar tidak menggabung
                        // semua pemanggilan ke satu slot.
                        let idx = call
                            .get("index")
                            .and_then(|i| i.as_u64())
                            .unwrap_or(tool_accs.len().saturating_sub(1) as u64);
                        let acc = tool_accs.entry(idx).or_default();
                        if let Some(id) = call.get("id").and_then(|x| x.as_str()) {
                            // Chunk lanjutan sering mengirim id kosong.
                            if !id.is_empty() {
                                acc.id = id.to_string();
                            }
                        }
                        if let Some(f) = call.get("function") {
                            if let Some(n) = f.get("name").and_then(|x| x.as_str()) {
                                if !n.is_empty() {
                                    acc.name = n.to_string();
                                }
                            }
                            if let Some(a) = f.get("arguments").and_then(|x| x.as_str()) {
                                acc.args.push_str(a);
                            }
                        }
                    }
                }
            }
        }

        let mut tool_calls: Vec<ToolCall> = Vec::new();
        for a in tool_accs.into_values().filter(|a| !a.name.is_empty()) {
            let arguments = serde_json::from_str::<Value>(&a.args).with_context(|| {
                format!("argumen untuk tool '{}' tidak valid: {}", a.name, a.args)
            })?;
            tool_calls.push(ToolCall {
                id: a.id,
                name: a.name,
                arguments,
            });
        }

        Ok(Completion {
            text: if text.is_empty() { None } else { Some(text) },
            tool_calls: if tool_calls.is_empty() { None } else { Some(tool_calls) },
            usage,
        })
    }

    /// Jalur non-streaming.
    async fn plain_chat(&self, messages: &[Message], tools: &[Tool]) -> Result<Completion> {
        let body = self.build_body(messages, tools, false)?;
        let resp = self.send(body).await?;
        let text = resp.text().await.context("Gagal membaca respons provider")?;
        let value: Value =
            serde_json::from_str(&text).context("Gagal menguraikan respons JSON dari provider")?;

        let message = value
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .context("Respons tidak memiliki 'choices[0].message'")?;

        let content = message
            .get("content")
            .and_then(|c| c.as_str())
            .map(|s| s.to_string());

        let tool_calls: Option<Vec<ToolCall>> = message
            .get("tool_calls")
            .and_then(|tc| tc.as_array())
            .map(|arr| -> Result<Vec<ToolCall>> {
                arr.iter()
                    .map(|tc| {
                        serde_json::from_value::<ToolCall>(tc.clone())
                            .context("tool_call dari provider tidak valid")
                    })
                    .collect()
            })
            .transpose()?
            .filter(|v: &Vec<ToolCall>| !v.is_empty());

        let usage = value.get("usage").map(|u| Usage {
            prompt_tokens: u.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
            completion_tokens: u
                .get("completion_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            cost_usd: 0.0,
        });

        Ok(Completion {
            text: content,
            tool_calls,
            usage,
        })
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
        on_delta: Option<DeltaFn<'_>>,
    ) -> Result<Completion> {
        match on_delta {
            Some(cb) => self.stream_chat(messages, tools, cb).await,
            None => self.plain_chat(messages, tools).await,
        }
    }
}

/// Adapter untuk Anthropic Messages API.
pub struct AnthropicProvider {
    name: String,
    base_url: String,
    api_key: String,
    model: String,
    max_tokens: u32,
    client: Client,
    timeout: Duration,
}

impl AnthropicProvider {
    pub fn new(config: &ProviderConfig, name: &str) -> Result<Self> {
        let base_url = config
            .base_url
            .clone()
            .unwrap_or_else(|| "https://api.anthropic.com/v1".to_string());
        let api_key = config
            .api_key
            .clone()
            .context("api_key diperlukan untuk provider Anthropic")?;
        let timeout = config.timeout();
        let client = Client::builder()
            .timeout(timeout)
            .build()
            .context("Gagal membangun HTTP client")?;
        Ok(Self {
            name: name.to_string(),
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            model: config.model.clone(),
            max_tokens: 4096,
            client,
            timeout,
        })
    }

    /// Susun `messages` Anthropic: system dipisah, tool result masuk sebagai user.
    fn build_messages(&self, messages: &[Message]) -> (Option<String>, Vec<Value>) {
        let mut system_parts: Vec<String> = Vec::new();
        let mut out: Vec<Value> = Vec::new();

        for m in messages {
            match m.role.as_str() {
                "system" => system_parts.push(m.content.clone()),
                "tool" => {
                    let block = serde_json::json!({
                        "type": "tool_result",
                        "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                        "content": m.content,
                    });
                    // Anthropic menuntut semua hasil tool satu giliran berada
                    // dalam satu pesan user, jadi gabungkan bila yang terakhir
                    // juga kumpulan tool_result.
                    let append = match out.last_mut() {
                        Some(Value::Object(last)) => {
                            let is_user = last.get("role").and_then(|r| r.as_str()) == Some("user");
                            let only_results = last
                                .get("content")
                                .and_then(|c| c.as_array())
                                .map(|blocks| {
                                    blocks.iter().all(|b| {
                                        b.get("type").and_then(|t| t.as_str()) == Some("tool_result")
                                    })
                                })
                                .unwrap_or(false);
                            if is_user && only_results {
                                last["content"].as_array_mut().map(|a| a.push(block.clone()));
                                true
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                    if !append {
                        out.push(serde_json::json!({
                            "role": "user",
                            "content": [block],
                        }));
                    }
                }
                "assistant" => {
                    let mut blocks: Vec<Value> = Vec::new();
                    if !m.content.is_empty() {
                        blocks.push(serde_json::json!({"type":"text","text":m.content}));
                    }
                    if let Some(ref calls) = m.tool_calls {
                        for c in calls {
                            blocks.push(serde_json::json!({
                                "type": "tool_use",
                                "id": c.id,
                                "name": c.name,
                                "input": c.arguments,
                            }));
                        }
                    }
                    if blocks.is_empty() {
                        blocks.push(serde_json::json!({"type":"text","text":""}));
                    }
                    out.push(serde_json::json!({"role":"assistant","content":blocks}));
                }
                _ => out.push(serde_json::json!({
                    "role": "user",
                    "content": [{ "type": "text", "text": m.content }],
                })),
            }
        }

        let system = if system_parts.is_empty() {
            None
        } else {
            Some(system_parts.join("\n"))
        };
        (system, out)
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn chat_complete(
        &self,
        messages: &[Message],
        tools: &[Tool],
        on_delta: Option<DeltaFn<'_>>,
    ) -> Result<Completion> {
        match on_delta {
            Some(cb) => {
                let body = self.request_body(messages, tools, true);
                let resp = self.send(&body).await?;
                self.read_stream(resp, cb).await
            }
            None => {
                let body = self.request_body(messages, tools, false);
                let resp = self.send(&body).await?;
                let raw = resp.text().await.context("Gagal membaca respons Anthropic")?;
                self.parse_anthropic(&raw)
            }
        }
    }
}

impl AnthropicProvider {
    /// Susun body permintaan; `stream` menyalakan SSE.
    fn request_body(&self, messages: &[Message], tools: &[Tool], stream: bool) -> Value {
        let (system, msgs) = self.build_messages(messages);

        let mut body = serde_json::json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "messages": msgs,
        });
        if let Some(sys) = system {
            body.as_object_mut()
                .unwrap()
                .insert("system".to_string(), Value::String(sys));
        }
        if !tools.is_empty() {
            let t: Vec<Value> = tools
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "name": t.function.name,
                        "description": t.function.description,
                        "input_schema": t.function.parameters,
                    })
                })
                .collect();
            body.as_object_mut()
                .unwrap()
                .insert("tools".to_string(), Value::Array(t));
        }
        if stream {
            body.as_object_mut()
                .unwrap()
                .insert("stream".to_string(), Value::Bool(true));
        }
        body
    }

    /// Kirim permintaan dengan retry untuk status sementara.
    async fn send(&self, body: &Value) -> Result<reqwest::Response> {
        let url = format!("{}/messages", self.base_url);
        let mut last_error = String::new();
        for attempt in 1..=MAX_ATTEMPTS {
            let resp = tokio::time::timeout(
                self.timeout,
                self.client
                    .post(&url)
                    .header("x-api-key", &self.api_key)
                    .header("anthropic-version", "2023-06-01")
                    .json(body)
                    .send(),
            )
            .await
            .context("Waktu habis saat mengirim permintaan ke Anthropic")?
            .context("Gagal mengirim permintaan ke Anthropic")?;

            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }

            let delay = retry_delay(attempt, &resp);
            let raw = resp.text().await.context("Gagal membaca respons Anthropic")?;
            last_error = format!("Provider {} mengembalikan status {}: {}", self.name, status, raw);
            let retryable = matches!(status.as_u16(), 408 | 409 | 429 | 500 | 502 | 503 | 504);
            if retryable && attempt < MAX_ATTEMPTS {
                tokio::time::sleep(delay).await;
                continue;
            }
            break;
        }

        Err(anyhow::anyhow!(last_error))
    }

    /// Baca SSE Anthropic: teks dan tool_use dirakit dari delta.
    async fn read_stream(
        &self,
        resp: reqwest::Response,
        on_delta: DeltaFn<'_>,
    ) -> Result<Completion> {
        let mut text = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut usage = Usage::default();
        let mut buf = String::new();
        // (id, name, argumen) untuk blok tool_use yang sedang dirakit.
        let mut current: Option<(String, String, String)> = None;
        let mut stream = resp.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("Gagal membaca stream Anthropic")?;
            buf.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                let Some(v) = sse_json(&line) else { continue };

                match v.get("type").and_then(|t| t.as_str()) {
                    Some("message_start") => {
                        if let Some(u) = v.pointer("/message/usage") {
                            usage.prompt_tokens =
                                u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                        }
                    }
                    Some("content_block_start") => {
                        let block = v.get("content_block");
                        if block.and_then(|b| b.get("type")).and_then(|t| t.as_str())
                            == Some("tool_use")
                        {
                            current = Some((
                                block
                                    .and_then(|b| b.get("id"))
                                    .and_then(|x| x.as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                                block
                                    .and_then(|b| b.get("name"))
                                    .and_then(|x| x.as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                                String::new(),
                            ));
                        }
                    }
                    Some("content_block_delta") => {
                        let delta = v.get("delta");
                        match delta.and_then(|d| d.get("type")).and_then(|t| t.as_str()) {
                            Some("text_delta") => {
                                if let Some(piece) =
                                    delta.and_then(|d| d.get("text")).and_then(|x| x.as_str())
                                {
                                    if !piece.is_empty() {
                                        text.push_str(piece);
                                        on_delta(piece.to_string());
                                    }
                                }
                            }
                            Some("input_json_delta") => {
                                if let Some(p) = delta
                                    .and_then(|d| d.get("partial_json"))
                                    .and_then(|x| x.as_str())
                                {
                                    if let Some((_, _, args)) = current.as_mut() {
                                        args.push_str(p);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some("content_block_stop") => {
                        if let Some((id, name, args)) = current.take() {
                            let arguments = if args.trim().is_empty() {
                                serde_json::json!({})
                            } else {
                                serde_json::from_str::<Value>(&args).with_context(|| {
                                    format!("argumen untuk tool '{name}' tidak valid: {args}")
                                })?
                            };
                            calls.push(ToolCall {
                                id,
                                name,
                                arguments,
                            });
                        }
                    }
                    Some("message_delta") => {
                        if let Some(o) = v
                            .pointer("/usage/output_tokens")
                            .and_then(|x| x.as_u64())
                        {
                            usage.completion_tokens = o;
                        }
                    }
                    _ => {}
                }
            }
        }

        Ok(Completion {
            text: if text.is_empty() { None } else { Some(text) },
            tool_calls: if calls.is_empty() { None } else { Some(calls) },
            usage: if usage.total() == 0 { None } else { Some(usage) },
        })
    }

    /// Urai respons Anthropic (non-streaming) menjadi Completion.
    fn parse_anthropic(&self, raw: &str) -> Result<Completion> {
        let value: Value =
            serde_json::from_str(raw).context("Gagal menguraikan respons Anthropic")?;
        let blocks = value
            .get("content")
            .and_then(|c| c.as_array())
            .context("Respons Anthropic tidak memiliki 'content'")?;

        let mut text = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        for b in blocks {
            match b.get("type").and_then(|t| t.as_str()) {
                Some("text") => {
                    if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                        text.push_str(t);
                    }
                }
                Some("tool_use") => {
                    calls.push(ToolCall {
                        id: b
                            .get("id")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        name: b
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        arguments: b.get("input").cloned().unwrap_or(Value::Null),
                    });
                }
                _ => {}
            }
        }

        let usage = value.get("usage").map(|u| Usage {
            prompt_tokens: u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
            completion_tokens: u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
            cost_usd: 0.0,
        });

        Ok(Completion {
            text: if text.is_empty() { None } else { Some(text) },
            tool_calls: if calls.is_empty() { None } else { Some(calls) },
            usage,
        })
    }
}

/// Ambil daftar model dari endpoint `{base_url}/models` (gaya OpenAI).
///
/// Provider yang tidak menyediakan endpoint ini akan gagal, dan pemanggil
/// perlu menyediakan isian manual.
pub async fn fetch_models(cfg: &ProviderConfig) -> Result<Vec<String>> {
    let base = cfg
        .base_url
        .clone()
        .context("base_url kosong, tidak bisa mengambil daftar model")?;
    let url = format!("{}/models", base.trim_end_matches('/'));

    let client = Client::builder()
        .timeout(cfg.timeout())
        .build()
        .context("Gagal membangun HTTP client")?;
    let mut req = client.get(&url);
    if let Some(key) = &cfg.api_key {
        req = match cfg.r#type {
            // Anthropic memakai x-api-key, bukan Bearer.
            ProviderType::Anthropic => req
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01"),
            ProviderType::OpenAICompatible => req.bearer_auth(key),
        };
    }

    let resp = tokio::time::timeout(cfg.timeout(), req.send())
        .await
        .context("Waktu habis menghubungi provider")?
        .context("Gagal menghubungi provider")?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow::anyhow!(
            "provider mengembalikan status {status}: {}",
            text.trim()
        ));
    }

    let value: Value = serde_json::from_str(&text).context("Respons bukan JSON")?;
    let mut models: Vec<String> = value
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|i| i.as_str()))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    models.dedup();

    if models.is_empty() {
        return Err(anyhow::anyhow!(
            "provider tidak menyediakan daftar model, isi manual"
        ));
    }
    Ok(models)
}

/// Registry yang menyediakan provider berdasarkan nama.
#[derive(Clone)]
pub struct ProviderRegistry {
    providers: std::sync::Arc<Vec<Box<dyn Provider>>>,
}

impl ProviderRegistry {
    /// Bangun registry dari konfigurasi aplikasi.
    pub fn from_config(config: &legus_config::AppConfig) -> Result<Self> {
        let mut providers: Vec<Box<dyn Provider>> = Vec::new();
        let mut problems: Vec<String> = Vec::new();

        for (name, cfg) in &config.providers {
            let built: Result<Box<dyn Provider>> = match cfg.r#type {
                ProviderType::OpenAICompatible => OpenAICompatibleProvider::new(cfg, name)
                    .map(|p| Box::new(p) as Box<dyn Provider>),
                ProviderType::Anthropic => {
                    AnthropicProvider::new(cfg, name).map(|p| Box::new(p) as Box<dyn Provider>)
                }
            };
            match built {
                // Satu entri rusak tidak boleh menggagalkan seluruh aplikasi.
                Ok(p) => providers.push(p),
                Err(e) => problems.push(format!("{name}: {e}")),
            }
        }

        if providers.is_empty() && !problems.is_empty() {
            return Err(anyhow::anyhow!(
                "tidak ada provider yang bisa dipakai: {}",
                problems.join("; ")
            ));
        }
        Ok(Self {
            providers: std::sync::Arc::new(providers),
        })
    }

    /// Bangun registry dari provider yang sudah dibuat (dipakai untuk pengujian).
    pub fn from_providers(providers: Vec<Box<dyn Provider>>) -> Self {
        Self {
            providers: std::sync::Arc::new(providers),
        }
    }

    pub fn get(&self, name: &str) -> Option<&dyn Provider> {
        self.providers.iter().find(|p| p.name() == name).map(|p| p.as_ref())
    }

    pub fn default(&self, config: &legus_config::AppConfig) -> Option<&dyn Provider> {
        let name = config.default_provider_name()?;
        self.get(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_toolcall_deserialize_parses_string_arguments() {
        let v = serde_json::json!({
            "id": "call_1",
            "type": "function",
            "function": { "name": "read", "arguments": "{\"path\":\"a.txt\"}" }
        });
        let tc: ToolCall = serde_json::from_value(v).unwrap();
        assert_eq!(tc.id, "call_1");
        assert_eq!(tc.name, "read");
        assert_eq!(tc.arguments.get("path").unwrap(), "a.txt");
    }

    #[test]
    fn test_toolcall_serialize_uses_openai_shape() {
        let tc = ToolCall {
            id: "x".to_string(),
            name: "ls".to_string(),
            arguments: serde_json::json!({"path": "."}),
        };
        let v = serde_json::to_value(&tc).unwrap();
        assert_eq!(v["type"], "function");
        assert_eq!(v["function"]["name"], "ls");
        // arguments harus string JSON, bukan objek.
        assert!(v["function"]["arguments"].is_string());
    }

    #[test]
    fn test_message_tool_has_tool_call_id() {
        let m = Message::tool("call_9", "isi");
        assert_eq!(m.tool_call_id.as_deref(), Some("call_9"));
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["tool_call_id"], "call_9");
        assert_eq!(v["role"], "tool");
    }

    #[test]
    fn test_backoff_grows_exponentially() {
        assert_eq!(backoff_delay(1).as_millis(), 500);
        assert_eq!(backoff_delay(2).as_millis(), 1000);
        assert_eq!(backoff_delay(3).as_millis(), 2000);
    }

    #[test]
    fn test_sse_json_parsing() {
        assert!(sse_json("data: [DONE]").is_none());
        assert!(sse_json("").is_none());
        let v = sse_json("data: {\"a\":1}").unwrap();
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn test_anthropic_merges_consecutive_tool_results() {
        let cfg = ProviderConfig {
            r#type: ProviderType::Anthropic,
            base_url: None,
            api_key: Some("k".to_string()),
            model: "claude".to_string(),
            timeout_secs: None,
            price_in: None,
            price_out: None,
        };
        let p = AnthropicProvider::new(&cfg, "anthropic").unwrap();
        let msgs = vec![
            Message::user("dua tool"),
            Message::tool("c1", "hasil 1"),
            Message::tool("c2", "hasil 2"),
        ];
        let (_sys, out) = p.build_messages(&msgs);
        // user prompt + satu pesan berisi dua tool_result
        assert_eq!(out.len(), 2, "tool_result harus digabung: {out:?}");
        assert_eq!(out[1]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn test_registry_skips_broken_provider() {
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            "rusak".to_string(),
            ProviderConfig {
                r#type: ProviderType::OpenAICompatible,
                base_url: None, // tanpa base_url: tidak bisa dibuat
                api_key: None,
                model: "m".to_string(),
                timeout_secs: None,
                price_in: None,
                price_out: None,
            },
        );
        providers.insert(
            "sehat".to_string(),
            ProviderConfig {
                r#type: ProviderType::OpenAICompatible,
                base_url: Some("http://localhost:1/v1".to_string()),
                api_key: None,
                model: "m".to_string(),
                timeout_secs: None,
                price_in: None,
                price_out: None,
            },
        );
        let cfg = legus_config::AppConfig {
            providers: providers.clone(),
            default_provider: Some("sehat".to_string()),
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
        };
        let registry = ProviderRegistry::from_config(&cfg).unwrap();
        assert!(registry.get("sehat").is_some());
        assert!(registry.get("rusak").is_none());

        // Semua rusak: harus gagal dengan pesan.
        providers.remove("sehat");
        let cfg = legus_config::AppConfig {
            providers,
            default_provider: None,
            max_iterations: None,
            max_context_tokens: None,
            compact_at_percent: None,
            lsp: std::collections::HashMap::new(),
        };
        assert!(ProviderRegistry::from_config(&cfg).is_err());
    }

    #[test]
    fn test_anthropic_maps_tool_result_to_user() {
        let cfg = ProviderConfig {
            r#type: ProviderType::Anthropic,
            base_url: None,
            api_key: Some("k".to_string()),
            model: "claude".to_string(),
            timeout_secs: None,
            price_in: None,
            price_out: None,
        };
        let p = AnthropicProvider::new(&cfg, "anthropic").unwrap();
        let msgs = vec![
            Message::system("sys"),
            Message::user("hai"),
            Message::tool("call_1", "hasil"),
        ];
        let (system, out) = p.build_messages(&msgs);
        assert_eq!(system.as_deref(), Some("sys"));
        assert_eq!(out.len(), 2);
        assert_eq!(out[1]["role"], "user");
        assert_eq!(out[1]["content"][0]["type"], "tool_result");
    }
}
