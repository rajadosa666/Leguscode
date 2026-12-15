//! Uji klien LSP melawan server tiruan (fake_lsp.py), tanpa rust-analyzer.

use legus_config::LspServerConfig;
use legus_runtime::lsp::LspClient;
use std::path::{Path, PathBuf};

fn fake_server() -> LspServerConfig {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake_lsp.py");
    LspServerConfig {
        command: "python3".to_string(),
        args: vec![script.to_string_lossy().to_string()],
    }
}

fn temp_source() -> PathBuf {
    let path = std::env::current_dir().unwrap().join("lsp_client_test.rs");
    std::fs::write(&path, "fn main() {\n    let x = 1;\n}\n").unwrap();
    path
}

#[tokio::test]
async fn test_definition_and_references() {
    let path = temp_source();
    let root = std::env::current_dir().unwrap();
    let mut client = LspClient::start(&fake_server(), &root).await.unwrap();
    client.open_document(&path, "rust").await.unwrap();

    let defs = client.definition(&path, 1, 8).await.unwrap();
    assert_eq!(defs.len(), 1, "harus satu definisi");
    assert!(defs[0].ends_with(":3:5"), "lokasi tak terduga: {}", defs[0]);

    let refs = client.references(&path, 1, 8, false).await.unwrap();
    assert_eq!(refs.len(), 1);
    assert!(refs[0].ends_with(":2:9"), "lokasi tak terduga: {}", refs[0]);

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn test_diagnostics_after_open() {
    let path = temp_source();
    let root = std::env::current_dir().unwrap();
    let mut client = LspClient::start(&fake_server(), &root).await.unwrap();
    client.open_document(&path, "rust").await.unwrap();

    let diags = client.diagnostics(&path).await;
    assert!(
        diags.iter().any(|d| d.contains("unused variable")),
        "diagnostik tak terlihat: {diags:?}"
    );

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn test_uri_roundtrip() {
    let root = std::env::current_dir().unwrap();
    let file = root.join("spasi nama.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();

    let uri = legus_runtime::lsp::path_to_uri(Path::new(&file));
    assert!(uri.contains("%20"), "spasi harus di-encode: {uri}");
    let back = legus_runtime::lsp::uri_to_path(&uri);
    assert!(back.ends_with("spasi nama.rs"), "hasil balik: {back}");

    let _ = std::fs::remove_file(&file);
}
