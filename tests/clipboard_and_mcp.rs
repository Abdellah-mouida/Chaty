use std::path::PathBuf;

use chaty::clipboard::{
    ClipboardProvider, ClipboardService, Osc52Clipboard, WaylandClipboard, X11Clipboard,
};
use chaty::config::ClipboardProviderPref;
use chaty::mcp::{
    LocalMcpServerConfig, McpConfigFile, McpTransportConfig, ServerApprovalMode,
    backup_codex_config, merge_mcp_view, validate_mcp_server_config,
};
use chaty::plugins::PluginRegistry;
use tempfile::tempdir;

#[test]
fn osc52_encodes_unicode_arabic_and_tmux() {
    let arabic = "مرحبا بالعالم\nline2";
    let plain = Osc52Clipboard::encode_sequence(arabic, false);
    assert!(plain.starts_with("\x1b]52;c;"));
    assert!(plain.ends_with("\x07"));

    let tmux = Osc52Clipboard::encode_sequence(arabic, true);
    assert!(tmux.starts_with("\x1bPtmux;\x1b\x1b]52;c;"));
    assert!(tmux.ends_with("\x1b\\"));
}

#[test]
fn clipboard_rejects_empty_and_missing_providers() {
    let svc = ClipboardService::new(ClipboardProviderPref::Auto, false);
    assert!(svc.copy_text("").is_err());

    let wl = WaylandClipboard::with_bin(None);
    assert!(!wl.is_available());
    assert!(wl.copy("hello").is_err());

    let x11 = X11Clipboard::with_bins(None, None);
    assert!(!x11.is_available());
    assert!(x11.copy("hello").is_err());

    let osc_off = Osc52Clipboard::new(false);
    assert!(!osc_off.is_available());
    assert!(osc_off.copy("hello").is_err());
}

#[test]
fn clipboard_invokes_mock_executable_without_shell_interpolation() {
    let dir = tempdir().unwrap();
    let out_file = dir.path().join("captured.txt");
    let script = dir.path().join("mock-wl-copy.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ncat > \"{}\"\n", out_file.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let provider = WaylandClipboard::with_bin(Some(PathBuf::from(&script)));
    let payload = "fn test() {\n    // مرحبا $(whoami) `id`\n}\n";
    provider.copy(payload).unwrap();
    let captured = std::fs::read_to_string(&out_file).unwrap();
    assert_eq!(captured, payload);
}

#[test]
fn mcp_config_validates_and_blocks_secrets_and_shell_metachars() {
    let bad_cmd = LocalMcpServerConfig {
        name: "bad".into(),
        transport: McpTransportConfig::Stdio {
            command: "sh; rm -rf /".into(),
            args: vec![],
            env_vars: vec![],
            cwd: None,
        },
        enabled: true,
        approved_by_user: true,
        approval_mode: ServerApprovalMode::AskEachTime,
        permissions_summary: vec![],
        external_cost_disclosure: None,
    };
    assert!(validate_mcp_server_config(&bad_cmd).is_err());

    let bad_env = LocalMcpServerConfig {
        name: "secret_leak".into(),
        transport: McpTransportConfig::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "server".into()],
            env_vars: vec!["GITHUB_TOKEN=ghp_123456".into()],
            cwd: None,
        },
        enabled: true,
        approved_by_user: true,
        approval_mode: ServerApprovalMode::AskEachTime,
        permissions_summary: vec![],
        external_cost_disclosure: None,
    };
    assert!(validate_mcp_server_config(&bad_env).is_err());

    let bad_http = LocalMcpServerConfig {
        name: "insecure_http".into(),
        transport: McpTransportConfig::Http {
            url: "http://example.com/mcp".into(),
            oauth_supported: true,
        },
        enabled: true,
        approved_by_user: true,
        approval_mode: ServerApprovalMode::AskEachTime,
        permissions_summary: vec![],
        external_cost_disclosure: None,
    };
    assert!(validate_mcp_server_config(&bad_http).is_err());

    let good = LocalMcpServerConfig {
        name: "github".into(),
        transport: McpTransportConfig::Http {
            url: "https://api.githubcopilot.com/mcp/".into(),
            oauth_supported: true,
        },
        enabled: true,
        approved_by_user: true,
        approval_mode: ServerApprovalMode::AskEachTime,
        permissions_summary: vec!["Read GitHub issues".into()],
        external_cost_disclosure: None,
    };
    let mut cfg = McpConfigFile::default();
    cfg.add_or_update(good).unwrap();
    let merged = merge_mcp_view(&cfg, &[]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].name, "github");
}

#[test]
fn codex_config_backup_and_plugin_approval_enforced() {
    let dir = tempdir().unwrap();
    let codex_home = dir.path().join("codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(codex_home.join("config.toml"), "model = \"gpt-5\"\n").unwrap();

    let backup = backup_codex_config(&codex_home).unwrap().unwrap();
    assert!(backup.exists());

    let plugins_path = dir.path().join("plugins.toml");
    let mut reg = PluginRegistry::load_or_init(&plugins_path).unwrap();
    // Unapproved plugin cannot be enabled silently
    assert!(reg.set_enabled("mcp-github", true).is_err());
    reg.install_and_approve("mcp-github").unwrap();
    assert!(reg.state.plugins["mcp-github"].enabled);
}
