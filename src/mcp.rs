use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::codex::{McpResourceEntry, McpServerRuntimeStatus, McpToolEntry};
use crate::errors::{ChatyError, Result};
use crate::security::{validate_https_url, write_atomic_secure};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "kebab-case")]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        /// Only environment variable NAMES are stored here — never secret values.
        #[serde(default)]
        env_vars: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
    },
    Http {
        url: String,
        #[serde(default)]
        oauth_supported: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServerApprovalMode {
    Deny,
    #[default]
    AskEachTime,
    AllowReadOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalMcpServerConfig {
    pub name: String,
    #[serde(flatten)]
    pub transport: McpTransportConfig,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub approved_by_user: bool,
    #[serde(default)]
    pub approval_mode: ServerApprovalMode,
    #[serde(default)]
    pub permissions_summary: Vec<String>,
    #[serde(default)]
    pub external_cost_disclosure: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfigFile {
    #[serde(default)]
    pub servers: BTreeMap<String, LocalMcpServerConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpConnectionLabel {
    Connected,
    Starting,
    Disconnected,
    AuthRequired,
    Failed,
    Disabled,
}

impl McpConnectionLabel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::Starting => "Starting",
            Self::Disconnected => "Disconnected",
            Self::AuthRequired => "Authentication required",
            Self::Failed => "Failed",
            Self::Disabled => "Disabled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct UnifiedMcpServer {
    pub name: String,
    pub transport_label: String,
    pub status: McpConnectionLabel,
    pub auth_status: String,
    pub enabled: bool,
    pub approved_by_user: bool,
    pub approval_mode: ServerApprovalMode,
    pub permissions_summary: Vec<String>,
    pub tools: Vec<McpToolEntry>,
    pub resources: Vec<McpResourceEntry>,
    pub resource_templates: Vec<String>,
    pub error: Option<String>,
    pub capabilities_summary: String,
    pub source_origin: String,
}

impl McpConfigFile {
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| ChatyError::Config(format!("Failed reading {}: {e}", path.display())))?;
        toml::from_str(&raw)
            .map_err(|e| ChatyError::Config(format!("Invalid MCP config TOML: {e}")))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let toml_str = toml::to_string_pretty(self)
            .map_err(|e| ChatyError::Config(format!("Failed serializing MCP config: {e}")))?;
        write_atomic_secure(path, toml_str.as_bytes())
    }

    pub fn add_or_update(&mut self, cfg: LocalMcpServerConfig) -> Result<()> {
        validate_mcp_server_config(&cfg)?;
        self.servers.insert(cfg.name.clone(), cfg);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        self.servers.remove(name).is_some()
    }

    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<()> {
        let entry = self
            .servers
            .get_mut(name)
            .ok_or_else(|| ChatyError::McpUnavailable {
                server: name.to_string(),
                message: "Server not configured in Chaty".into(),
            })?;
        entry.enabled = enabled;
        Ok(())
    }
}

pub fn validate_mcp_server_config(cfg: &LocalMcpServerConfig) -> Result<()> {
    let name = cfg.name.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ChatyError::Config(
            "MCP server name must be non-empty alphanumeric, '-' or '_'".into(),
        ));
    }

    match &cfg.transport {
        McpTransportConfig::Stdio {
            command,
            args,
            env_vars,
            cwd,
        } => {
            if command.trim().is_empty() {
                return Err(ChatyError::Config("Stdio command cannot be empty".into()));
            }
            if command.contains('\0')
                || command.contains('\n')
                || command.contains(';')
                || command.contains('|')
                || command.contains('&')
            {
                return Err(ChatyError::Security(
                    "Stdio executable must be a clean command/path without shell metacharacters"
                        .into(),
                ));
            }
            for arg in args {
                if arg.contains('\0') {
                    return Err(ChatyError::Security(
                        "Stdio argument contains NUL byte".into(),
                    ));
                }
            }
            for var_name in env_vars {
                if var_name.contains('=') || var_name.trim().is_empty() {
                    return Err(ChatyError::Security(format!(
                        "Store only environment variable names (e.g. GITHUB_TOKEN), never secret values: '{var_name}'"
                    )));
                }
            }
            if let Some(dir) = cwd {
                let p = Path::new(dir);
                if !p.is_absolute() {
                    return Err(ChatyError::Security(
                        "MCP stdio working directory must be an absolute path".into(),
                    ));
                }
            }
        }
        McpTransportConfig::Http { url, .. } => {
            validate_https_url(url, true)?;
        }
    }
    Ok(())
}

/// Creates a timestamped backup of ~/.codex/config.toml before any user-confirmed Codex config edit.
pub fn backup_codex_config(codex_home: &Path) -> Result<Option<PathBuf>> {
    let cfg = codex_home.join("config.toml");
    if !cfg.exists() {
        return Ok(None);
    }
    let backup = codex_home.join(format!(
        "config.toml.chaty-backup-{}",
        chrono::Utc::now().timestamp()
    ));
    let bytes = fs::read(&cfg)?;
    write_atomic_secure(&backup, &bytes)?;
    Ok(Some(backup))
}

pub fn merge_mcp_view(
    local: &McpConfigFile,
    runtime_list: &[McpServerRuntimeStatus],
) -> Vec<UnifiedMcpServer> {
    let mut map: BTreeMap<String, UnifiedMcpServer> = BTreeMap::new();

    for rt in runtime_list {
        let status = match rt.runtime_status.as_deref() {
            Some("connected") => McpConnectionLabel::Connected,
            Some("starting") => McpConnectionLabel::Starting,
            Some("authenticationRequired") => McpConnectionLabel::AuthRequired,
            Some("failed") => McpConnectionLabel::Failed,
            Some("disabled") => McpConnectionLabel::Disabled,
            _ => {
                if rt.auth_status == "notLoggedIn" {
                    McpConnectionLabel::AuthRequired
                } else {
                    McpConnectionLabel::Disconnected
                }
            }
        };

        let transport_label = if let Some(url) = &rt.http_url {
            format!("Streamable HTTP ({url})")
        } else if let Some(origin) = &rt.http_origin {
            format!("Streamable HTTP ({origin})")
        } else {
            "Stdio (Codex runtime)".to_string()
        };

        let capabilities_summary = rt
            .server_capabilities
            .as_ref()
            .and_then(|c| serde_json::to_string(c).ok())
            .unwrap_or_else(|| "none reported".into());

        map.insert(
            rt.name.clone(),
            UnifiedMcpServer {
                name: rt.name.clone(),
                transport_label,
                status,
                auth_status: rt.auth_status.clone(),
                enabled: !matches!(rt.runtime_status.as_deref(), Some("disabled")),
                approved_by_user: true,
                approval_mode: ServerApprovalMode::AskEachTime,
                permissions_summary: vec![
                    "Runtime-managed tool permissions (approval gated)".to_string(),
                ],
                tools: rt.tools.clone(),
                resources: rt.resources.clone(),
                resource_templates: rt.resource_templates.clone(),
                error: rt.tools_error.clone(),
                capabilities_summary,
                source_origin: "Codex Runtime".to_string(),
            },
        );
    }

    for (name, cfg) in &local.servers {
        let transport_label = match &cfg.transport {
            McpTransportConfig::Stdio { command, args, .. } => {
                format!("Stdio ({command} {})", args.join(" "))
                    .trim()
                    .to_string()
            }
            McpTransportConfig::Http { url, .. } => format!("Streamable HTTP ({url})"),
        };

        if let Some(existing) = map.get_mut(name) {
            existing.enabled = cfg.enabled;
            existing.approved_by_user = cfg.approved_by_user;
            existing.approval_mode = cfg.approval_mode;
            if !cfg.permissions_summary.is_empty() {
                existing.permissions_summary = cfg.permissions_summary.clone();
            }
            existing.source_origin = "Chaty + Codex Runtime".to_string();
        } else {
            map.insert(
                name.clone(),
                UnifiedMcpServer {
                    name: name.clone(),
                    transport_label,
                    status: if cfg.enabled {
                        McpConnectionLabel::Disconnected
                    } else {
                        McpConnectionLabel::Disabled
                    },
                    auth_status: "local-policy".to_string(),
                    enabled: cfg.enabled,
                    approved_by_user: cfg.approved_by_user,
                    approval_mode: cfg.approval_mode,
                    permissions_summary: if cfg.permissions_summary.is_empty() {
                        vec!["Explicit user approval required before execution".to_string()]
                    } else {
                        cfg.permissions_summary.clone()
                    },
                    tools: Vec::new(),
                    resources: Vec::new(),
                    resource_templates: Vec::new(),
                    error: None,
                    capabilities_summary: "Configured in ~/.config/chaty/mcp.toml".to_string(),
                    source_origin: "Chaty Isolated Config".to_string(),
                },
            );
        }
    }

    map.into_values().collect()
}
