use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Component, PathBuf};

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

/// Validasi path: hanya izinkan path relatif di dalam working directory.
/// Tolak absolute path dan path yang mengandung `..`.
fn validate_path(path: &str) -> Result<PathBuf> {
    let p = PathBuf::from(path);

    // Tolak absolute path
    if p.is_absolute() {
        return Err(anyhow::anyhow!("Path absolut tidak diizinkan: {path}"));
    }

    // Tolak komponen `..` (traversal di luar working directory)
    for component in p.components() {
        if matches!(component, Component::ParentDir) {
            return Err(anyhow::anyhow!("Path tidak boleh mengandung '..': {path}"));
        }
    }

    Ok(p)
}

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
    let p = validate_path(path)?;
    let content = std::fs::read_to_string(&p)
        .with_context(|| format!("Gagal membaca {}", p.display()))?;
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
    let p = validate_path(path)?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Gagal membuat direktori {}", parent.display()))?;
    }
    std::fs::write(&p, content).with_context(|| format!("Gagal menulis {}", p.display()))?;
    Ok(ToolResult {
        success: true,
        output: format!("Berhasil menulis {} byte ke {}", content.len(), p.display()),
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
    let p = validate_path(path)?;

    let mut content = std::fs::read_to_string(&p)
        .with_context(|| format!("Gagal membaca {}", p.display()))?;

    if !content.contains(old_str) {
        return Err(anyhow::anyhow!("Tidak dapat menemukan teks lama dalam {}", p.display()));
    }

    content = content.replace(old_str, new_str);
    std::fs::write(&p, &content).with_context(|| format!("Gagal menulis {}", p.display()))?;

    Ok(ToolResult {
        success: true,
        output: format!("Berhasil mengedit {}", p.display()),
    })
}

fn list_dir(args: Value) -> Result<ToolResult> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or(".");
    let p = validate_path(path)?;
    let mut entries: Vec<String> = std::fs::read_dir(&p)
        .with_context(|| format!("Gagal membaca direktori {}", p.display()))?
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
    let p = validate_path(path)?;

    let re = regex::Regex::new(pattern).map_err(|e| anyhow::anyhow!("Regex tidak valid: {e}"))?;
    let mut results: Vec<String> = Vec::new();

    // Telusuri rekursif, lewati direktori berat yang tidak berguna untuk pencarian kode.
    const SKIP_DIRS: [&str; 6] = [".git", "target", "node_modules", ".harness", "dist", "build"];
    const MAX_DEPTH: usize = 12;
    const MAX_RESULTS: usize = 200;

    fn walk(
        dir: &std::path::Path,
        re: &regex::Regex,
        results: &mut Vec<String>,
        depth: usize,
    ) {
        if depth > MAX_DEPTH || results.len() >= MAX_RESULTS {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            if results.len() >= MAX_RESULTS {
                return;
            }
            let path = entry.path();
            if path.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                walk(&path, re, results, depth + 1);
            } else if path.is_file() {
                let Ok(content) = std::fs::read_to_string(&path) else { continue };
                for (i, line) in content.lines().enumerate() {
                    if re.is_match(line) {
                        results.push(format!("{}:{}: {}", path.display(), i + 1, line));
                        if results.len() >= MAX_RESULTS {
                            return;
                        }
                    }
                }
            }
        }
    }

    walk(&p, &re, &mut results, 0);

    Ok(ToolResult {
        success: true,
        output: if results.is_empty() {
            "Tidak ada kecocokan.".to_string()
        } else {
            results.join("\n")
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

    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_path_rejects_absolute() {
        let result = validate_path("/etc/passwd");
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_path_rejects_parent_dir() {
        let result = validate_path("../etc/passwd");
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_path_rejects_nested_parent_dir() {
        let result = validate_path("foo/../../etc/passwd");
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_path_allows_relative() {
        let result = validate_path("foo/bar.txt");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), PathBuf::from("foo/bar.txt"));
    }

    #[test]
    fn test_validate_path_allows_current_dir() {
        let result = validate_path(".");
        assert!(result.is_ok());
    }
}
