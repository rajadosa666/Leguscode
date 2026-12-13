use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Hasil eksekusi sebuah tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub success: bool,
    pub output: String,
}

/// Definisi tool yang tersedia.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Fungsi eksekusi tool.
type ToolFn = Box<dyn Fn(Value) -> Result<ToolResult> + Send + Sync>;

/// Registry yang menyimpan dan mengeksekusi built-in tools.
pub struct ToolRegistry {
    tools: HashMap<String, ToolDef>,
    handlers: HashMap<String, ToolFn>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self {
            tools: HashMap::new(),
            handlers: HashMap::new(),
        }
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Daftarkan sebuah tool beserta handler-nya.
    pub fn register(&mut self, def: ToolDef, handler: ToolFn) {
        let name = def.name.clone();
        self.tools.insert(name.clone(), def);
        self.handlers.insert(name, handler);
    }

    /// Kembalikan semua definisi tools untuk dikirim ke LLM.
    pub fn list(&self) -> Vec<ToolDef> {
        self.tools.values().cloned().collect()
    }

    /// Eksekusi tool berdasarkan nama dan argumen JSON.
    pub fn execute(&self, name: &str, arguments: Value) -> Result<ToolResult> {
        let handler = self
            .handlers
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("Tool '{name}' tidak terdaftar"))?;
        handler(arguments)
    }
}

// Built-in tools MVP: read, write, edit, grep, ls, bash

fn read_file(args: Value) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' diperlukan untuk tool read"))?;
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Gagal membaca {path}: {e}"))?;
    Ok(ToolResult {
        success: true,
        output: content,
    })
}

fn write_file(args: Value) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' diperlukan untuk tool write"))?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'content' diperlukan untuk tool write"))?;
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent).map_err(|e| anyhow::anyhow!("Gagal membuat direktori: {e}"))?;
    }
    std::fs::write(path, content).map_err(|e| anyhow::anyhow!("Gagal menulis {path}: {e}"))?;
    Ok(ToolResult {
        success: true,
        output: format!("Berhasil menulis {} byte ke {}", content.len(), path),
    })
}

fn edit_file(args: Value) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' diperlukan untuk tool edit"))?;
    let old_str = args
        .get("old_string")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'old_string' diperlukan untuk tool edit"))?;
    let new_str = args
        .get("new_string")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'new_string' diperlukan untuk tool edit"))?;

    let mut content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Gagal membaca {path}: {e}"))?;

    if !content.contains(old_str) {
        return Err(anyhow::anyhow!("Tidak dapat menemukan teks lama dalam {path}"));
    }

    content = content.replace(old_str, new_str);
    std::fs::write(path, &content).map_err(|e| anyhow::anyhow!("Gagal menulis {path}: {e}"))?;

    Ok(ToolResult {
        success: true,
        output: format!("Berhasil mengedit {}", path),
    })
}

fn list_dir(args: Value) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or(".");
    let mut entries: Vec<String> = std::fs::read_dir(path)
        .map_err(|e| anyhow::anyhow!("Gagal membaca direktori {path}: {e}"))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    entries.sort();
    Ok(ToolResult {
        success: true,
        output: entries.join("\n"),
    })
}

fn grep_files(args: Value) -> Result<ToolResult> {
    let pattern = args
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'pattern' diperlukan untuk tool grep"))?;
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");

    let re = regex::Regex::new(pattern).map_err(|e| anyhow::anyhow!("Regex tidak valid: {e}"))?;
    let mut results: Vec<String> = Vec::new();

    for entry in std::fs::read_dir(path).map_err(|e| anyhow::anyhow!("Gagal membaca {path}: {e}"))? {
        let entry = entry.map_err(|e| anyhow::anyhow!("Gagal membaca entri: {e}"))?;
        let path = entry.path();
        if path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                for (i, line) in content.lines().enumerate() {
                    if re.is_match(line) {
                        results.push(format!("{}:{}: {}", path.display(), i + 1, line));
                    }
                }
            }
        }
    }

    Ok(ToolResult {
        success: true,
        output: if results.is_empty() {
            "Tidak ada kecocokan.".to_string()
        } else {
            results.join("\n")
        },
    })
}

fn run_bash(args: Value) -> Result<ToolResult> {
    let command = args
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'command' diperlukan untuk tool bash"))?;

    let output = if cfg!(target_os = "windows") {
        std::process::Command::new("cmd")
            .arg("/C")
            .arg(command)
            .output()
            .map_err(|e| anyhow::anyhow!("Gagal menjalankan perintah: {e}"))?
    } else {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .output()
            .map_err(|e| anyhow::anyhow!("Gagal menjalankan perintah: {e}"))?
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let mut result = String::new();
    if !stdout.is_empty() {
        result.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !result.is_empty() {
            result.push_str("\n--- STDERR ---\n");
        }
        result.push_str(&stderr);
    }

    Ok(ToolResult {
        success: output.status.success(),
        output: if result.is_empty() {
            "(tidak ada output)".to_string()
        } else {
            result
        },
    })
}

pub fn default_tools() -> ToolRegistry {
    let mut registry = ToolRegistry::new();

    registry.register(
        ToolDef {
            name: "read".to_string(),
            description: "Membaca isi berkas dari sistem berkas".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur berkas yang akan dibaca" }
                },
                "required": ["path"]
            }),
        },
        Box::new(read_file),
    );

    registry.register(
        ToolDef {
            name: "write".to_string(),
            description: "Menulis konten ke berkas (membuat direktori induk jika perlu)".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur berkas yang akan ditulis" },
                    "content": { "type": "string", "description": "Konten berkas" }
                },
                "required": ["path", "content"]
            }),
        },
        Box::new(write_file),
    );

    registry.register(
        ToolDef {
            name: "edit".to_string(),
            description: "Mengganti teks lama dengan teks baru dalam sebuah berkas".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur berkas yang akan diedit" },
                    "old_string": { "type": "string", "description": "Teks lama yang akan diganti" },
                    "new_string": { "type": "string", "description": "Teks baru sebagai pengganti" }
                },
                "required": ["path", "old_string", "new_string"]
            }),
        },
        Box::new(edit_file),
    );

    registry.register(
        ToolDef {
            name: "ls".to_string(),
            description: "Daftar isi direktori".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Jalur direktori (default: '.')" }
                },
            }),
        },
        Box::new(list_dir),
    );

    registry.register(
        ToolDef {
            name: "grep".to_string(),
            description: "Cari pola teks dalam berkas di sebuah direktori".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Pola regex yang dicari" },
                    "path": { "type": "string", "description": "Jalur direktori (default: '.')" }
                },
                "required": ["pattern"]
            }),
        },
        Box::new(grep_files),
    );

    registry.register(
        ToolDef {
            name: "bash".to_string(),
            description: "Jalankan perintah shell (butuh konfirmasi pengguna)".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Perintah shell yang dijalankan" }
                },
                "required": ["command"]
            }),
        },
        Box::new(run_bash),
    );

    registry
}
