use std::io::Write;
use std::os::unix::fs::PermissionsExt;

use chaty::domain::{ConversationSource, MessageRole};
use chaty::history::{ImportLimits, build_continuation_context, parse_chatgpt_export_zip};
use chaty::security::{
    AppPaths, redact_secrets, validate_https_url, validate_safe_relative_path, write_atomic_secure,
};
use tempfile::tempdir;
use zip::write::SimpleFileOptions;

#[test]
fn secret_redaction_strips_tokens_and_keys() {
    let raw = r#"Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc.def {"access_token":"secret123","user_code":"ABCD-EFGH"} https://auth.example.com/cb?code=xyz999&state=st1 sk-proj-1234567890abcdef"#;
    let safe = redact_secrets(raw);
    assert!(!safe.contains("eyJhbGci"));
    assert!(!safe.contains("secret123"));
    assert!(!safe.contains("ABCD-EFGH"));
    assert!(!safe.contains("xyz999"));
    assert!(!safe.contains("1234567890abcdef"));
    assert!(safe.contains("[REDACTED]"));
}

#[test]
fn xdg_dirs_and_atomic_files_use_strict_permissions() {
    let dir = tempdir().unwrap();
    let paths = AppPaths::from_base(dir.path());
    paths.ensure_dirs().unwrap();

    let mode = std::fs::metadata(&paths.config_dir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);

    write_atomic_secure(&paths.config_file, b"theme = \"amoled\"\n").unwrap();
    let file_mode = std::fs::metadata(&paths.config_file)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);
}

#[test]
fn path_traversal_and_http_url_validation() {
    assert!(validate_safe_relative_path("../etc/passwd").is_err());
    assert!(validate_safe_relative_path("/abs/path").is_err());
    assert!(validate_safe_relative_path("ok/file.json").is_ok());

    assert!(validate_https_url("https://mcp.example.com/sse", false).is_ok());
    assert!(validate_https_url("http://remote.example.com/mcp", false).is_err());
    assert!(validate_https_url("http://127.0.0.1:8080/cb", true).is_ok());
}

#[test]
fn zip_importer_blocks_traversal_and_decompression_bombs() {
    let dir = tempdir().unwrap();

    // 1. Traversal attack zip
    let evil_zip = dir.path().join("evil.zip");
    {
        let f = std::fs::File::create(&evil_zip).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        zw.start_file("../../etc/cron.d/pwn", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(b"boom").unwrap();
        zw.finish().unwrap();
    }
    assert!(parse_chatgpt_export_zip(&evil_zip, &ImportLimits::default()).is_err());

    // 2. Decompression size bomb protection
    let bomb_zip = dir.path().join("bomb.zip");
    {
        let f = std::fs::File::create(&bomb_zip).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        zw.start_file("conversations.json", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(&vec![b' '; 4096]).unwrap();
        zw.finish().unwrap();
    }
    let tiny_limits = ImportLimits {
        max_entry_bytes: 512,
        max_total_bytes: 512,
        ..ImportLimits::default()
    };
    assert!(parse_chatgpt_export_zip(&bomb_zip, &tiny_limits).is_err());
}

#[test]
fn zip_importer_parses_official_chatgpt_export_and_builds_continuation_context() {
    let dir = tempdir().unwrap();
    let export_zip = dir.path().join("chatgpt-export.zip");
    let sample_json = serde_json::json!([
        {
            "id": "conv-abc",
            "title": "Rust Ownership Help",
            "create_time": 1700000000.0,
            "update_time": 1700000100.0,
            "default_model_slug": "gpt-4o",
            "current_node": "n2",
            "mapping": {
                "n0": {
                    "id": "n0",
                    "parent": null,
                    "message": null
                },
                "n1": {
                    "id": "n1",
                    "parent": "n0",
                    "message": {
                        "id": "m1",
                        "author": { "role": "user" },
                        "create_time": 1700000010.0,
                        "content": { "content_type": "text", "parts": ["Explain lifetimes in Rust."] }
                    }
                },
                "n2": {
                    "id": "n2",
                    "parent": "n1",
                    "message": {
                        "id": "m2",
                        "author": { "role": "assistant" },
                        "create_time": 1700000020.0,
                        "metadata": { "model_slug": "gpt-4o" },
                        "content": { "content_type": "text", "parts": ["Lifetimes tie references to scopes."] }
                    }
                }
            }
        }
    ]);

    {
        let f = std::fs::File::create(&export_zip).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        zw.start_file("conversations.json", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(serde_json::to_string(&sample_json).unwrap().as_bytes())
            .unwrap();
        zw.finish().unwrap();
    }

    let (_, _, parsed) = parse_chatgpt_export_zip(&export_zip, &ImportLimits::default()).unwrap();
    assert_eq!(parsed.len(), 1);
    let (conv, msgs) = &parsed[0];
    assert_eq!(conv.source, ConversationSource::Imported);
    assert_eq!(conv.title, "Rust Ownership Help");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, MessageRole::User);
    assert_eq!(msgs[1].role, MessageRole::Assistant);
    assert_eq!(msgs[0].created_at, 1700000010);

    let ctx = build_continuation_context(&conv.title, msgs, 4096);
    assert!(ctx.contains("Rust Ownership Help"));
    assert!(ctx.contains("Explain lifetimes in Rust."));
    assert!(ctx.contains("Lifetimes tie references to scopes."));
}
