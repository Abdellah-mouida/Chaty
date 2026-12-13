use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::errors::{ChatyError, Result};
use crate::security::write_atomic_secure;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: String,
    pub selected_model: Option<String>,
    pub appearance: AppearanceConfig,
    pub clipboard: ClipboardConfig,
    pub security: SecurityConfig,
    pub keybindings: KeybindingsConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: "amoled".to_string(),
            selected_model: None,
            appearance: AppearanceConfig::default(),
            clipboard: ClipboardConfig::default(),
            security: SecurityConfig::default(),
            keybindings: KeybindingsConfig::default(),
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

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            show_sidebar: true,
            compact_spacing: false,
            animations: true,
            mouse_enabled: true,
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
