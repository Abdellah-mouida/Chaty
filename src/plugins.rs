use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::errors::{ChatyError, Result};
use crate::security::write_atomic_secure;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IntegrationType {
    McpBridge,
    BuiltInAdapter,
    ExternalExtension,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub display_name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub integration_type: IntegrationType,
    #[serde(default)]
    pub required_permissions: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub supported_capabilities: Vec<String>,
    #[serde(default)]
    pub third_party_cost_note: Option<String>,
    #[serde(default)]
    pub mcp_server_template: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPluginState {
    pub manifest: PluginManifest,
    pub installed: bool,
    pub enabled: bool,
    pub approved_by_user: bool,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginsFile {
    #[serde(default)]
    pub plugins: BTreeMap<String, InstalledPluginState>,
}

pub struct PluginRegistry {
    pub state: PluginsFile,
}

impl PluginRegistry {
    pub fn load_or_init(path: &Path) -> Result<Self> {
        let mut state = if path.exists() {
            let raw = fs::read_to_string(path).map_err(|e| {
                ChatyError::Config(format!("Failed reading {}: {e}", path.display()))
            })?;
            toml::from_str::<PluginsFile>(&raw)
                .map_err(|e| ChatyError::Config(format!("Invalid plugins.toml: {e}")))?
        } else {
            PluginsFile::default()
        };

        // Catalog of safe, MCP-backed integration descriptors (never auto-enabled, no native code exec).
        for manifest in default_catalog() {
            state
                .plugins
                .entry(manifest.id.clone())
                .or_insert_with(|| InstalledPluginState {
                    manifest,
                    installed: false,
                    enabled: false,
                    approved_by_user: false,
                    config: BTreeMap::new(),
                });
        }

        Ok(Self { state })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let toml_str = toml::to_string_pretty(&self.state)
            .map_err(|e| ChatyError::Config(format!("Failed serializing plugins.toml: {e}")))?;
        write_atomic_secure(path, toml_str.as_bytes())
    }

    pub fn validate_manifest(m: &PluginManifest) -> Result<()> {
        if m.id.trim().is_empty()
            || !m
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ChatyError::Security("Invalid plugin id".into()));
        }
        if m.display_name.trim().is_empty() || m.version.trim().is_empty() {
            return Err(ChatyError::Config(
                "Plugin manifest requires display_name and version".into(),
            ));
        }
        Ok(())
    }

    pub fn install_and_approve(&mut self, id: &str) -> Result<()> {
        let p = self
            .state
            .plugins
            .get_mut(id)
            .ok_or_else(|| ChatyError::Config(format!("Unknown plugin '{id}'")))?;
        Self::validate_manifest(&p.manifest)?;
        p.installed = true;
        p.approved_by_user = true;
        p.enabled = true;
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        let p = self
            .state
            .plugins
            .get_mut(id)
            .ok_or_else(|| ChatyError::Config(format!("Unknown plugin '{id}'")))?;
        if enabled && !p.approved_by_user {
            return Err(ChatyError::Security(
                "Plugin must be explicitly approved by user before activation".into(),
            ));
        }
        p.enabled = enabled;
        Ok(())
    }

    pub fn uninstall(&mut self, id: &str) -> Result<()> {
        let p = self
            .state
            .plugins
            .get_mut(id)
            .ok_or_else(|| ChatyError::Config(format!("Unknown plugin '{id}'")))?;
        p.installed = false;
        p.enabled = false;
        p.approved_by_user = false;
        Ok(())
    }
}

fn default_catalog() -> Vec<PluginManifest> {
    vec![
        PluginManifest {
            id: "mcp-filesystem".into(),
            display_name: "Filesystem (MCP)".into(),
            version: "1.0.0".into(),
            description: "Scoped read-only or user-approved directory access via official MCP filesystem server.".into(),
            author: "Chaty Catalog".into(),
            integration_type: IntegrationType::McpBridge,
            required_permissions: vec!["Read/list explicitly chosen directories".into()],
            dependencies: vec!["npx or mcp-server-filesystem".into()],
            supported_capabilities: vec!["tools".into(), "resources".into()],
            third_party_cost_note: None,
            mcp_server_template: Some("npx -y @modelcontextprotocol/server-filesystem".into()),
        },
        PluginManifest {
            id: "mcp-github".into(),
            display_name: "GitHub (MCP)".into(),
            version: "1.0.0".into(),
            description: "Inspect repositories, issues, and PRs using an external GitHub MCP server.".into(),
            author: "Chaty Catalog".into(),
            integration_type: IntegrationType::McpBridge,
            required_permissions: vec!["HTTPS access to GitHub API".into(), "Env var GITHUB_PERSONAL_ACCESS_TOKEN".into()],
            dependencies: vec!["GitHub account / PAT or OAuth".into()],
            supported_capabilities: vec!["tools".into()],
            third_party_cost_note: Some("Requires a GitHub account; external API limits apply.".into()),
            mcp_server_template: Some("https://api.githubcopilot.com/mcp/".into()),
        },
        PluginManifest {
            id: "mcp-docs".into(),
            display_name: "Documentation Search (MCP)".into(),
            version: "1.0.0".into(),
            description: "Query up-to-date library and framework documentation through an external MCP server.".into(),
            author: "Chaty Catalog".into(),
            integration_type: IntegrationType::McpBridge,
            required_permissions: vec!["Outbound HTTPS requests".into()],
            dependencies: vec!["External docs MCP endpoint".into()],
            supported_capabilities: vec!["tools".into()],
            third_party_cost_note: Some("External service may enforce its own free/paid tiers.".into()),
            mcp_server_template: None,
        },
        PluginManifest {
            id: "mcp-sqlite".into(),
            display_name: "Database Inspector (MCP)".into(),
            version: "1.0.0".into(),
            description: "Read-only SQL schema & query inspection over local SQLite/Postgres via MCP.".into(),
            author: "Chaty Catalog".into(),
            integration_type: IntegrationType::McpBridge,
            required_permissions: vec!["Local database file or DB connection string".into()],
            dependencies: vec!["External DB MCP server".into()],
            supported_capabilities: vec!["tools".into(), "resources".into()],
            third_party_cost_note: None,
            mcp_server_template: None,
        },
    ]
}
