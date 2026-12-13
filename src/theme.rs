use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ratatui::style::Color;
use serde::{Deserialize, Serialize};

use crate::config::{AmoledAccent, ColorMode};
use crate::errors::{ChatyError, Result};
use crate::security::{validate_safe_relative_path, write_atomic_secure};

pub const BUILTIN_THEMES: &[(&str, &str)] = &[
    ("amoled", include_str!("../themes/amoled.toml")),
    ("kali-blue", include_str!("../themes/kali-blue.toml")),
    ("dracula", include_str!("../themes/dracula.toml")),
    ("nord", include_str!("../themes/nord.toml")),
    ("gruvbox", include_str!("../themes/gruvbox.toml")),
    (
        "solarized-dark",
        include_str!("../themes/solarized-dark.toml"),
    ),
    ("light", include_str!("../themes/light.toml")),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeFile {
    pub name: String,
    pub colors: ThemeColorsRaw,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeColorsRaw {
    pub background: String,
    pub surface: String,
    pub surface_elevated: String,
    pub surface_active: String,
    pub primary: String,
    pub primary_hover: String,
    pub text_primary: String,
    pub text_secondary: String,
    pub text_muted: String,
    pub border: String,
    #[serde(default)]
    pub border_subtle: Option<String>,
    pub border_active: String,
    pub success: String,
    pub warning: String,
    pub error: String,
    pub info: String,
    pub user_message: String,
    pub assistant_message: String,
    pub code_background: String,
    pub selection_background: String,
    #[serde(default)]
    pub accent_muted: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub background: Color,
    pub surface: Color,
    pub surface_elevated: Color,
    pub surface_active: Color,
    pub primary: Color,
    pub primary_hover: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub border: Color,
    pub border_subtle: Color,
    pub border_active: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,
    pub user_message: Color,
    pub assistant_message: Color,
    pub code_background: Color,
    pub selection_background: Color,
    pub accent_muted: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveColorDepth {
    Truecolor,
    Ansi256,
    Ansi16,
    NoColor,
}

pub fn detect_color_depth(mode: ColorMode) -> EffectiveColorDepth {
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) || mode == ColorMode::NoColor {
        return EffectiveColorDepth::NoColor;
    }
    match mode {
        ColorMode::Truecolor => EffectiveColorDepth::Truecolor,
        ColorMode::Ansi256 => EffectiveColorDepth::Ansi256,
        ColorMode::Ansi16 => EffectiveColorDepth::Ansi16,
        ColorMode::NoColor => EffectiveColorDepth::NoColor,
        ColorMode::Auto => {
            let colorterm = std::env::var("COLORTERM")
                .unwrap_or_default()
                .to_lowercase();
            if colorterm.contains("truecolor") || colorterm.contains("24bit") {
                return EffectiveColorDepth::Truecolor;
            }
            let term = std::env::var("TERM").unwrap_or_default().to_lowercase();
            if term.contains("256color") {
                EffectiveColorDepth::Ansi256
            } else if term == "dumb" {
                EffectiveColorDepth::NoColor
            } else {
                EffectiveColorDepth::Ansi16
            }
        }
    }
}

pub fn parse_hex_rgb(hex: &str) -> Result<(u8, u8, u8)> {
    let s = hex.trim();
    let s = s
        .strip_prefix('#')
        .ok_or_else(|| ChatyError::Config(format!("Expected #RRGGBB color, got '{hex}'")))?;
    if s.len() != 6 {
        return Err(ChatyError::Config(format!(
            "Expected 6 hex digits in '{hex}'"
        )));
    }
    let r = u8::from_str_radix(&s[0..2], 16)
        .map_err(|_| ChatyError::Config(format!("Invalid red hex in '{hex}'")))?;
    let g = u8::from_str_radix(&s[2..4], 16)
        .map_err(|_| ChatyError::Config(format!("Invalid green hex in '{hex}'")))?;
    let b = u8::from_str_radix(&s[4..6], 16)
        .map_err(|_| ChatyError::Config(format!("Invalid blue hex in '{hex}'")))?;
    Ok((r, g, b))
}

fn adapt_color(hex: &str, depth: EffectiveColorDepth, is_background: bool) -> Result<Color> {
    let (r, g, b) = parse_hex_rgb(hex)?;
    Ok(match depth {
        EffectiveColorDepth::NoColor => Color::Reset,
        EffectiveColorDepth::Truecolor => Color::Rgb(r, g, b),
        EffectiveColorDepth::Ansi256 => Color::Indexed(rgb_to_xterm256(r, g, b)),
        EffectiveColorDepth::Ansi16 => rgb_to_ansi16(r, g, b, is_background),
    })
}

fn rgb_to_xterm256(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        if r < 8 {
            return 16;
        }
        if r > 248 {
            return 231;
        }
        return (((r as f32 - 8.0) / 247.0) * 24.0).round() as u8 + 232;
    }
    let ri = ((r as f32 / 255.0) * 5.0).round() as u8;
    let gi = ((g as f32 / 255.0) * 5.0).round() as u8;
    let bi = ((b as f32 / 255.0) * 5.0).round() as u8;
    16 + 36 * ri + 6 * gi + bi
}

fn rgb_to_ansi16(r: u8, g: u8, b: u8, is_bg: bool) -> Color {
    let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    if is_bg && luma < 45.0 {
        return Color::Black;
    }
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max - min < 28 {
        return if luma > 180.0 {
            Color::White
        } else if luma > 95.0 {
            Color::Gray
        } else {
            Color::DarkGray
        };
    }
    if r > g && r > b {
        if g > 140 { Color::Yellow } else { Color::Red }
    } else if g >= r && g >= b {
        Color::Green
    } else if g > 140 {
        Color::Cyan
    } else {
        Color::Blue
    }
}

impl ThemeFile {
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(ChatyError::Config("Theme name cannot be empty".into()));
        }
        for c in [
            Some(&self.colors.background),
            Some(&self.colors.surface),
            Some(&self.colors.surface_elevated),
            Some(&self.colors.surface_active),
            Some(&self.colors.primary),
            Some(&self.colors.primary_hover),
            Some(&self.colors.text_primary),
            Some(&self.colors.text_secondary),
            Some(&self.colors.text_muted),
            Some(&self.colors.border),
            self.colors.border_subtle.as_ref(),
            Some(&self.colors.border_active),
            Some(&self.colors.success),
            Some(&self.colors.warning),
            Some(&self.colors.error),
            Some(&self.colors.info),
            Some(&self.colors.user_message),
            Some(&self.colors.assistant_message),
            Some(&self.colors.code_background),
            Some(&self.colors.selection_background),
            self.colors.accent_muted.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            parse_hex_rgb(c)?;
        }
        Ok(())
    }

    pub fn compile(&self, id: &str, depth: EffectiveColorDepth) -> Result<Theme> {
        self.validate()?;
        let border_subtle_hex = self
            .colors
            .border_subtle
            .as_deref()
            .unwrap_or(&self.colors.border);
        let accent_muted_hex = self
            .colors
            .accent_muted
            .as_deref()
            .unwrap_or(&self.colors.selection_background);
        Ok(Theme {
            id: id.to_string(),
            name: self.name.clone(),
            background: adapt_color(&self.colors.background, depth, true)?,
            surface: adapt_color(&self.colors.surface, depth, true)?,
            surface_elevated: adapt_color(&self.colors.surface_elevated, depth, true)?,
            surface_active: adapt_color(&self.colors.surface_active, depth, true)?,
            primary: adapt_color(&self.colors.primary, depth, false)?,
            primary_hover: adapt_color(&self.colors.primary_hover, depth, false)?,
            text_primary: adapt_color(&self.colors.text_primary, depth, false)?,
            text_secondary: adapt_color(&self.colors.text_secondary, depth, false)?,
            text_muted: adapt_color(&self.colors.text_muted, depth, false)?,
            border: adapt_color(&self.colors.border, depth, false)?,
            border_subtle: adapt_color(border_subtle_hex, depth, false)?,
            border_active: adapt_color(&self.colors.border_active, depth, false)?,
            success: adapt_color(&self.colors.success, depth, false)?,
            warning: adapt_color(&self.colors.warning, depth, false)?,
            error: adapt_color(&self.colors.error, depth, false)?,
            info: adapt_color(&self.colors.info, depth, false)?,
            user_message: adapt_color(&self.colors.user_message, depth, true)?,
            assistant_message: adapt_color(&self.colors.assistant_message, depth, true)?,
            code_background: adapt_color(&self.colors.code_background, depth, true)?,
            selection_background: adapt_color(&self.colors.selection_background, depth, true)?,
            accent_muted: adapt_color(accent_muted_hex, depth, true)?,
        })
    }
}

pub struct ThemeManager {
    themes: BTreeMap<String, ThemeFile>,
}

impl ThemeManager {
    pub fn load(themes_dir: &Path) -> Self {
        let mut themes = BTreeMap::new();
        for (id, raw) in BUILTIN_THEMES {
            if let Ok(parsed) = toml::from_str::<ThemeFile>(raw) {
                themes.insert((*id).to_string(), parsed);
            }
        }
        if let Ok(entries) = fs::read_dir(themes_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("toml")
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                    && stem != "high-contrast"
                    && validate_safe_relative_path(stem).is_ok()
                    && let Ok(raw) = fs::read_to_string(&path)
                    && let Ok(parsed) = toml::from_str::<ThemeFile>(&raw)
                    && parsed.validate().is_ok()
                {
                    themes.insert(stem.to_string(), parsed);
                }
            }
        }
        Self { themes }
    }

    /// Seeds missing built-in themes into ~/.config/chaty/themes without overwriting existing files.
    pub fn seed_missing_builtins(themes_dir: &Path) -> Result<()> {
        for (id, raw) in BUILTIN_THEMES {
            let dest = themes_dir.join(format!("{id}.toml"));
            if !dest.exists() {
                write_atomic_secure(&dest, raw.as_bytes())?;
            }
        }
        Ok(())
    }

    pub fn import_theme_file(&mut self, themes_dir: &Path, src: &Path) -> Result<String> {
        let stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| ChatyError::Config("Theme filename missing stem".into()))?;
        validate_safe_relative_path(stem)?;
        let raw = fs::read_to_string(src).map_err(|e| {
            ChatyError::Config(format!("Failed reading theme {}: {e}", src.display()))
        })?;
        let parsed: ThemeFile = toml::from_str(&raw)
            .map_err(|e| ChatyError::Config(format!("Invalid theme TOML: {e}")))?;
        parsed.validate()?;
        let dest = themes_dir.join(format!("{stem}.toml"));
        write_atomic_secure(&dest, raw.as_bytes())?;
        self.themes.insert(stem.to_string(), parsed);
        Ok(stem.to_string())
    }

    pub fn list(&self) -> Vec<(String, String)> {
        self.themes
            .iter()
            .map(|(id, tf)| (id.clone(), tf.name.clone()))
            .collect()
    }

    pub fn is_default_theme(id: &str) -> bool {
        matches!(id, "amoled" | "default" | "chaty-default")
    }

    pub fn resolve(&self, id: &str, mode: ColorMode) -> Theme {
        self.resolve_with_accent(id, AmoledAccent::Blue, mode)
    }

    pub fn resolve_with_accent(&self, id: &str, accent: AmoledAccent, mode: ColorMode) -> Theme {
        let depth = detect_color_depth(mode);
        let normalized = if Self::is_default_theme(id) {
            "amoled"
        } else {
            id
        };
        let chosen_id = if self.themes.contains_key(normalized) {
            normalized
        } else {
            "amoled"
        };
        let mut tf = self
            .themes
            .get(chosen_id)
            .expect("built-in amoled theme always present")
            .clone();

        if chosen_id == "amoled" {
            let (acc, hover, muted) = accent.tokens();
            tf.name = format!("Chaty Default ({})", accent.label());
            tf.colors.primary = acc.to_string();
            tf.colors.primary_hover = hover.to_string();
            tf.colors.border_active = acc.to_string();
            tf.colors.selection_background = muted.to_string();
            tf.colors.accent_muted = Some(muted.to_string());
        }

        tf.compile(chosen_id, depth).unwrap_or_else(|_| {
            toml::from_str::<ThemeFile>(BUILTIN_THEMES[0].1)
                .unwrap()
                .compile("amoled", depth)
                .unwrap()
        })
    }
}
