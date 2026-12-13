use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::errors::{ChatyError, Result};
use crate::security::write_atomic_secure;
use crate::workspace::WorkspacePermissions;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: String,
    pub selected_model: Option<String>,
    pub auto_name_conversations: bool,
    pub appearance: AppearanceConfig,
    pub clipboard: ClipboardConfig,
    pub security: SecurityConfig,
    pub keybindings: KeybindingsConfig,
    pub workspace: WorkspacePermissions,
    pub dcp: DcpConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: "amoled".to_string(),
            selected_model: None,
            auto_name_conversations: true,
            appearance: AppearanceConfig::default(),
            clipboard: ClipboardConfig::default(),
            security: SecurityConfig::default(),
            keybindings: KeybindingsConfig::default(),
            workspace: WorkspacePermissions::default(),
            dcp: DcpConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DcpStrategy {
    #[default]
    Balanced,
    DeduplicateTools,
    PurgeErrors,
    CodexCompaction,
}

impl DcpStrategy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Balanced => "Balanced (Prune + Compact)",
            Self::DeduplicateTools => "Deduplicate Tool Outputs",
            Self::PurgeErrors => "Purge Stale Tool Errors",
            Self::CodexCompaction => "Codex Server Compaction",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Balanced => Self::DeduplicateTools,
            Self::DeduplicateTools => Self::PurgeErrors,
            Self::PurgeErrors => Self::CodexCompaction,
            Self::CodexCompaction => Self::Balanced,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DcpConfig {
    pub enabled: bool,
    pub auto_compress: bool,
    pub max_context_threshold: u64,
    pub min_context_threshold: u64,
    pub strategy: DcpStrategy,
    pub turn_protection: usize,
    pub show_notifications: bool,
}

impl Default for DcpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_compress: true,
            max_context_threshold: 210_000,
            min_context_threshold: 150_000,
            strategy: DcpStrategy::Balanced,
            turn_protection: 4,
            show_notifications: true,
        }
    }
}

impl DcpConfig {
    pub fn validate(&self, model_capacity: Option<u64>) -> Result<()> {
        if self.min_context_threshold == 0 || self.max_context_threshold == 0 {
            return Err(ChatyError::Config(
                "DCP thresholds must be greater than zero.".into(),
            ));
        }
        if self.min_context_threshold >= self.max_context_threshold {
            return Err(ChatyError::Config(format!(
                "DCP minimum threshold ({}) must be lower than maximum threshold ({}).",
                self.min_context_threshold, self.max_context_threshold
            )));
        }
        if let Some(cap) = model_capacity
            && self.max_context_threshold > cap
        {
            return Err(ChatyError::Config(format!(
                "DCP maximum threshold ({}) exceeds active model context capacity ({cap}).",
                self.max_context_threshold
            )));
        }
        Ok(())
    }

    /// Returns `(effective_max, effective_min)` clamped safely to model capacity if smaller.
    pub fn effective_thresholds(&self, model_capacity: Option<u64>) -> (u64, u64) {
        match model_capacity {
            Some(cap) if cap > 0 && self.max_context_threshold > cap => {
                let eff_max = ((cap as f64) * 0.85) as u64;
                let eff_min = ((cap as f64) * 0.60) as u64;
                (
                    eff_max.max(2),
                    eff_min.max(1).min(eff_max.saturating_sub(1)),
                )
            }
            _ => (self.max_context_threshold, self.min_context_threshold),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AmoledAccent {
    #[default]
    Blue,
    Orange,
    Pink,
    Green,
}

impl AmoledAccent {
    pub const ALL: &'static [AmoledAccent] = &[Self::Blue, Self::Orange, Self::Pink, Self::Green];

    pub fn id(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Orange => "orange",
            Self::Pink => "pink",
            Self::Green => "green",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "AMOLED Blue",
            Self::Orange => "AMOLED Orange",
            Self::Pink => "AMOLED Pink",
            Self::Green => "AMOLED Green",
        }
    }

    /// Returns `(accent, accent_hover, accent_muted)`.
    pub fn tokens(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Blue => ("#3D8BFF", "#65A3FF", "#182840"),
            Self::Orange => ("#FF9F43", "#FFB86C", "#352313"),
            Self::Pink => ("#F472B6", "#F79ACB", "#351B2B"),
            Self::Green => ("#35C98A", "#63DBA5", "#123126"),
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Blue => Self::Orange,
            Self::Orange => Self::Pink,
            Self::Pink => Self::Green,
            Self::Green => Self::Blue,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub show_sidebar: bool,
    pub compact_spacing: bool,
    pub animations: bool,
    pub mouse_enabled: bool,
    pub amoled_accent: AmoledAccent,
    pub color_mode: ColorMode,
}

impl AppearanceConfig {
    pub fn mouse_mode_label(&self) -> &'static str {
        if self.mouse_enabled {
            "Chaty Mouse Controls"
        } else {
            "Native Terminal Selection"
        }
    }
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            show_sidebar: true,
            compact_spacing: false,
            animations: true,
            // Native terminal text selection is the default; users may opt into Chaty Mouse Controls.
            mouse_enabled: false,
            amoled_accent: AmoledAccent::Blue,
            color_mode: ColorMode::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorMode {
    Auto,
    Truecolor,
    Ansi256,
    Ansi16,
    NoColor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipboardConfig {
    pub provider: ClipboardProviderPref,
    pub osc52_fallback: bool,
    pub copy_markdown_by_default: bool,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            provider: ClipboardProviderPref::Auto,
            osc52_fallback: true,
            copy_markdown_by_default: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClipboardProviderPref {
    Auto,
    Wayland,
    X11,
    Osc52,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    /// Conservative approval policy sent to Codex App Server ("untrusted" | "on-request").
    pub approval_policy: String,
    /// Conservative sandbox mode ("read-only" | "workspace-write").
    pub sandbox_mode: String,
    pub max_import_archive_mb: u64,
    pub diagnostic_logging: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            approval_policy: "untrusted".to_string(),
            sandbox_mode: "read-only".to_string(),
            max_import_archive_mb: 512,
            diagnostic_logging: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindingsConfig {
    pub command_palette: String,
    pub new_chat: String,
    pub search: String,
    pub toggle_sidebar: String,
    pub theme_selector: String,
    pub model_selector: String,
    pub copy_focused: String,
    pub copy_yank: String,
    pub settings: String,
    pub clear_composer: String,
    pub quit: String,
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            command_palette: "Ctrl+K".to_string(),
            new_chat: "Ctrl+N".to_string(),
            search: "Ctrl+P".to_string(),
            toggle_sidebar: "Ctrl+B".to_string(),
            theme_selector: "Ctrl+T".to_string(),
            model_selector: "Ctrl+M".to_string(),
            copy_focused: "Ctrl+Shift+C".to_string(),
            copy_yank: "y".to_string(),
            settings: "Ctrl+,".to_string(),
            clear_composer: "Ctrl+L".to_string(),
            quit: "Ctrl+Q".to_string(),
        }
    }
}

impl AppConfig {
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| ChatyError::Config(format!("Failed reading {}: {e}", path.display())))?;
        toml::from_str(&raw).map_err(|e| ChatyError::Config(format!("Invalid config TOML: {e}")))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let toml_str = toml::to_string_pretty(self)
            .map_err(|e| ChatyError::Config(format!("Failed serializing config: {e}")))?;
        write_atomic_secure(path, toml_str.as_bytes())
    }
}
