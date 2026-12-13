use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::app::AppRuntime;
use crate::clipboard::ClipboardService;
use crate::codex::{
    CodexClient, CodexEvent, LoginStartResult, detect_codex_version, find_codex_executable,
};
use crate::config::AppConfig;
use crate::errors::{ChatyError, Result};
use crate::history::{ImportLimits, parse_chatgpt_export_zip};
use crate::mcp::{McpConfigFile, merge_mcp_view};
use crate::plugins::PluginRegistry;
use crate::security::{AppPaths, init_logging, open_url_in_browser, validate_https_url};
use crate::storage::Storage;
use crate::theme::ThemeManager;

#[derive(Debug, Parser)]
#[command(
    name = "chaty",
    version,
    about = "Chaty — native terminal AI conversation client powered by your ChatGPT account"
)]
pub struct Cli {
    /// Emit machine-readable JSON where supported
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Authenticate with your existing ChatGPT account
    Login {
        /// Use device-code flow (useful over SSH or headless terminals)
        #[arg(long)]
        device_code: bool,
    },
    /// Sign out of the active ChatGPT account
    Logout,
    /// Show authentication, runtime, and rate-limit status
    Status,
    /// List account-backed models discovered from the Codex App Server
    Models,
    /// List recent native and imported conversations
    History {
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Import an official ChatGPT ZIP export archive
    Import {
        /// Path to chatgpt-export.zip
        archive: PathBuf,
    },
    /// List available themes
    Themes,
    /// Set active theme (e.g. amoled, kali-blue, dracula, nord, gruvbox, solarized-dark, light, high-contrast)
    Theme { name: String },
    /// Inspect MCP servers configured in Codex and Chaty
    Mcp {
        #[command(subcommand)]
        action: McpSubcommand,
    },
    /// List configured MCP servers and plugin integrations
    Integrations,
    /// Run environment, Codex runtime, clipboard, storage, and security checks
    Doctor,
    /// Print Chaty version information
    Version,
}

#[derive(Debug, Subcommand)]
pub enum McpSubcommand {
    /// List discovered and local MCP servers
    List,
    /// Show MCP server status, auth state, tools, and resources
    Status,
}

pub async fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    let paths = AppPaths::resolve()?;
    let cfg = AppConfig::load_or_default(&paths.config_file).unwrap_or_default();
    init_logging(&paths, cfg.security.diagnostic_logging);

    match cli.command {
        None => {
            let app = AppRuntime::bootstrap(paths)?;
            app.run_tui().await
        }
        Some(Command::Version) => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "name": "chaty",
                        "version": env!("CARGO_PKG_VERSION"),
                        "runtime": "official-codex-app-server"
                    })
                );
            } else {
                println!("chaty {}", env!("CARGO_PKG_VERSION"));
            }
            Ok(())
        }
        Some(Command::Themes) => {
            paths.ensure_dirs()?;
            ThemeManager::seed_missing_builtins(&paths.themes_dir)?;
            let mgr = ThemeManager::load(&paths.themes_dir);
            let active = cfg.theme;
            if cli.json {
                let items: Vec<_> = mgr
                    .list()
                    .into_iter()
                    .map(|(id, name)| serde_json::json!({ "id": id, "name": name, "active": id == active }))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items).unwrap());
            } else {
                for (id, name) in mgr.list() {
                    let marker = if id == active { "*" } else { " " };
                    println!("{marker} {id:<16} {name}");
                }
            }
            Ok(())
        }
        Some(Command::Theme { name }) => {
            paths.ensure_dirs()?;
            ThemeManager::seed_missing_builtins(&paths.themes_dir)?;
            let mgr = ThemeManager::load(&paths.themes_dir);
            let exists = mgr.list().iter().any(|(id, _)| id == &name);
            if !exists {
                return Err(ChatyError::Config(format!(
                    "Unknown theme '{name}'. Run `chaty themes` to list available themes."
                )));
            }
            let mut next_cfg = cfg;
            next_cfg.theme = name.clone();
            next_cfg.save(&paths.config_file)?;
            println!("Active theme set to '{name}'.");
            Ok(())
        }
        Some(Command::Import { archive }) => {
            paths.ensure_dirs()?;
            let limits = ImportLimits {
                max_archive_bytes: cfg.security.max_import_archive_mb * 1024 * 1024,
                ..ImportLimits::default()
            };
            let (batch_id, archive_name, items) = parse_chatgpt_export_zip(&archive, &limits)?;
            let mut storage = Storage::open(&paths.db_file)?;
            let (convs, msgs) =
                storage.import_conversations_batch(&batch_id, &archive_name, &items)?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "batch_id": batch_id,
                        "archive": archive_name,
                        "conversations": convs,
                        "messages": msgs
                    })
                );
            } else {
                println!("Imported {convs} conversations ({msgs} messages) from {archive_name}.");
            }
            Ok(())
        }
        Some(Command::History { limit }) => {
            paths.ensure_dirs()?;
            let storage = Storage::open(&paths.db_file)?;
            let list = storage.list_conversations(None, true, false, limit, 0)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&list).unwrap());
            } else if list.is_empty() {
                println!("No local conversations yet.");
            } else {
                for c in list {
                    let tag = if c.source == crate::domain::ConversationSource::Imported {
                        "imported"
                    } else {
                        "native"
                    };
                    println!("[{tag:<8}] {:<38} {}", c.id, c.title);
                }
            }
            Ok(())
        }
        Some(Command::Doctor) => run_doctor(&paths, &cfg, cli.json).await,
        Some(Command::Login { device_code }) => run_login(device_code).await,
        Some(Command::Logout) => run_logout().await,
        Some(Command::Status) => run_status(cli.json).await,
        Some(Command::Models) => run_models(cli.json).await,
        Some(Command::Mcp { action }) => run_mcp(&paths, action, cli.json).await,
        Some(Command::Integrations) => run_integrations(&paths, cli.json).await,
    }
}

async fn connect_codex() -> Result<(
    std::sync::Arc<CodexClient>,
    tokio::sync::mpsc::UnboundedReceiver<CodexEvent>,
)> {
    let bin = find_codex_executable().ok_or_else(|| {
        ChatyError::RuntimeUnavailable(
            "Codex CLI not found in PATH. Install with `npm install -g @openai/codex`.".into(),
        )
    })?;
    let (client, rx) = CodexClient::spawn_official(&bin, &[]).await?;
    client.initialize().await?;
    Ok((client, rx))
}

async fn run_login(device_code: bool) -> Result<()> {
    let (client, mut rx) = connect_codex().await?;
    let res = if device_code {
        client.account_login_device_code().await?
    } else {
        client.account_login_chatgpt().await?
    };

    match res {
        LoginStartResult::Browser { login_id, auth_url } => {
            validate_https_url(&auth_url, true)?;
            println!("Authorizing ChatGPT account (loginId: {login_id})...");
            if open_url_in_browser(&auth_url).is_err() {
                println!("Open this URL in your browser:\n{auth_url}");
            } else {
                println!("Browser opened. Waiting for sign-in confirmation...");
            }
        }
        LoginStartResult::DeviceCode {
            verification_url,
            user_code,
            ..
        } => {
            validate_https_url(&verification_url, false)?;
            println!("Open: {verification_url}");
            println!("Enter one-time code: {user_code}");
            println!("Waiting for sign-in confirmation...");
        }
    }

    let timeout = tokio::time::sleep(std::time::Duration::from_secs(180));
    tokio::pin!(timeout);

    loop {
        tokio::select! {
            _ = &mut timeout => {
                client.shutdown().await;
                return Err(ChatyError::AuthExpired("Login timed out".into()));
            }
            Some(ev) = rx.recv() => {
                if let CodexEvent::LoginCompleted { success, error, .. } = ev {
                    client.shutdown().await;
                    if success {
                        println!("Successfully signed in with ChatGPT.");
                        return Ok(());
                    }
                    return Err(ChatyError::AuthExpired(
                        error.unwrap_or_else(|| "Login failed".into()),
                    ));
                }
            }
        }
    }
}

async fn run_logout() -> Result<()> {
    let (client, _) = connect_codex().await?;
    client.account_logout().await?;
    client.shutdown().await;
    println!("Signed out of ChatGPT account.");
    Ok(())
}

async fn run_status(as_json: bool) -> Result<()> {
    let codex_bin = find_codex_executable();
    let codex_ver = codex_bin
        .as_deref()
        .and_then(|b| detect_codex_version(b).ok());
    let (client, _) = connect_codex().await?;
    let auth = client.account_read(false).await?;
    let rl = client.rate_limits_read().await.ok().flatten();
    client.shutdown().await;

    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| ".".into());

    if as_json {
        println!(
            "{}",
            serde_json::json!({
                "codex_bin": codex_bin,
                "codex_version": codex_ver,
                "auth": auth,
                "rate_limits": rl,
                "workspace": cwd,
                "billing_model": "chatgpt-account-only"
            })
        );
    } else {
        println!("Codex CLI: {}", codex_ver.as_deref().unwrap_or("unknown"));
        println!("Workspace: {cwd}");
        println!("Auth status: {auth:?}");
        if let Some(r) = rl
            && let Some(p) = r.primary
        {
            let reset = p
                .countdown_label(chrono::Utc::now().timestamp())
                .unwrap_or_else(|| "unknown".into());
            println!(
                "Primary quota: {:.1}% remaining ({:.1}% used, resets {reset})",
                p.remaining_percent(),
                p.used_percent
            );
        }
        println!("Billing mode: ChatGPT account only (no API key fallback)");
    }
    Ok(())
}

async fn run_models(as_json: bool) -> Result<()> {
    let (client, _) = connect_codex().await?;
    let models = client.model_list().await?;
    client.shutdown().await;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&models).unwrap());
    } else if models.is_empty() {
        println!("No models returned. Sign in with `chaty login` first.");
    } else {
        for m in models.into_iter().filter(|m| !m.hidden) {
            let def = if m.is_default { "*" } else { " " };
            let ctx = m
                .context_window
                .map(|c| format!("{}k", c / 1000))
                .unwrap_or_else(|| "unknown".into());
            println!(
                "{def} {:<20} {:<20} ctx:{:<8} {}",
                m.model, m.display_name, ctx, m.description
            );
        }
    }
    Ok(())
}

async fn run_mcp(paths: &AppPaths, action: McpSubcommand, as_json: bool) -> Result<()> {
    let local = McpConfigFile::load_or_default(&paths.mcp_file)?;
    let runtime = match connect_codex().await {
        Ok((client, _)) => {
            let list = client.mcp_server_status_list().await.unwrap_or_default();
            client.shutdown().await;
            list
        }
        Err(_) => Vec::new(),
    };
    let merged = merge_mcp_view(&local, &runtime);
    if as_json {
        let out: Vec<_> = merged
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name,
                    "status": s.status.as_str(),
                    "auth_status": s.auth_status,
                    "transport": s.transport_label,
                    "tools": s.tools.len(),
                    "resources": s.resources.len(),
                    "source": s.source_origin,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(());
    }
    match action {
        McpSubcommand::List | McpSubcommand::Status => {
            if merged.is_empty() {
                println!("No MCP servers configured.");
            } else {
                for s in merged {
                    println!(
                        "{:<18} {:<22} tools:{:<3} res:{:<3} [{}]",
                        s.name,
                        s.status.as_str(),
                        s.tools.len(),
                        s.resources.len(),
                        s.transport_label
                    );
                }
            }
        }
    }
    Ok(())
}

async fn run_integrations(paths: &AppPaths, as_json: bool) -> Result<()> {
    let plugins = PluginRegistry::load_or_init(&paths.plugins_file)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&plugins.state).unwrap());
    } else {
        println!("Plugin adapters (permission-gated):");
        for p in plugins.state.plugins.values() {
            println!(
                "  {:<18} installed={:<5} enabled={:<5} — {}",
                p.manifest.id, p.installed, p.enabled, p.manifest.display_name
            );
        }
    }
    run_mcp(paths, McpSubcommand::List, as_json).await
}

async fn run_doctor(paths: &AppPaths, cfg: &AppConfig, as_json: bool) -> Result<()> {
    paths.ensure_dirs()?;
    let storage_ok = Storage::open(&paths.db_file).is_ok();
    let clip = ClipboardService::new(cfg.clipboard.provider, cfg.clipboard.osc52_fallback);
    let cdiag = clip.diagnostics();
    let codex_bin = find_codex_executable();
    let codex_ver = codex_bin
        .as_deref()
        .and_then(|b| detect_codex_version(b).ok());

    let runtime_ok = if let Ok((client, _)) = connect_codex().await {
        client.shutdown().await;
        true
    } else {
        false
    };

    if as_json {
        println!(
            "{}",
            serde_json::json!({
                "chaty_version": env!("CARGO_PKG_VERSION"),
                "codex_bin": codex_bin,
                "codex_version": codex_ver,
                "runtime_handshake_ok": runtime_ok,
                "storage_ok": storage_ok,
                "clipboard_provider": cdiag.active_provider,
                "wayland_display": cdiag.wayland_display,
                "wl_copy_found": cdiag.wl_copy_found,
                "x11_display": cdiag.x11_display,
                "xclip_found": cdiag.xclip_found,
                "xsel_found": cdiag.xsel_found,
                "osc52_supported": cdiag.osc52_supported,
                "config_dir": paths.config_dir,
                "data_dir": paths.data_dir,
            })
        );
    } else {
        println!("Chaty Doctor (v{})", env!("CARGO_PKG_VERSION"));
        println!(
            "  Codex binary:       {}",
            codex_bin
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "NOT FOUND".into())
        );
        println!(
            "  Codex version:      {}",
            codex_ver.unwrap_or_else(|| "unknown".into())
        );
        println!(
            "  App Server RPC:     {}",
            if runtime_ok { "OK" } else { "UNAVAILABLE" }
        );
        println!(
            "  SQLite DB:          {} ({})",
            if storage_ok { "OK" } else { "ERROR" },
            paths.db_file.display()
        );
        println!("  Clipboard active:   {}", cdiag.active_provider);
        println!(
            "  Wayland wl-copy:    {} (WAYLAND_DISPLAY={})",
            cdiag.wl_copy_found, cdiag.wayland_display
        );
        println!(
            "  X11 xclip / xsel:   {} / {} (DISPLAY={})",
            cdiag.xclip_found, cdiag.xsel_found, cdiag.x11_display
        );
        println!("  OSC52 fallback:     {}", cdiag.osc52_supported);
        println!(
            "  Config directory:   {} (0700)",
            paths.config_dir.display()
        );
    }
    Ok(())
}
