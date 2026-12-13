use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::config::ClipboardProviderPref;
use crate::errors::{ChatyError, Result};

pub trait ClipboardProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn copy(&self, content: &str) -> Result<()>;
    fn is_available(&self) -> bool;
}

pub struct WaylandClipboard {
    bin: Option<PathBuf>,
}

impl Default for WaylandClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl WaylandClipboard {
    pub fn new() -> Self {
        Self {
            bin: find_binary("wl-copy"),
        }
    }

    pub fn with_bin(bin: Option<PathBuf>) -> Self {
        Self { bin }
    }
}

impl ClipboardProvider for WaylandClipboard {
    fn name(&self) -> &'static str {
        "wayland (wl-copy)"
    }

    fn is_available(&self) -> bool {
        self.bin.is_some() && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }

    fn copy(&self, content: &str) -> Result<()> {
        let bin = self
            .bin
            .as_ref()
            .ok_or_else(|| ChatyError::ClipboardUnavailable("wl-copy not installed".into()))?;
        run_clipboard_pipe(bin, &[], content)
    }
}

pub struct X11Clipboard {
    xclip: Option<PathBuf>,
    xsel: Option<PathBuf>,
}

impl Default for X11Clipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl X11Clipboard {
    pub fn new() -> Self {
        Self {
            xclip: find_binary("xclip"),
            xsel: find_binary("xsel"),
        }
    }

    pub fn with_bins(xclip: Option<PathBuf>, xsel: Option<PathBuf>) -> Self {
        Self { xclip, xsel }
    }
}

impl ClipboardProvider for X11Clipboard {
    fn name(&self) -> &'static str {
        if self.xclip.is_some() {
            "x11 (xclip)"
        } else {
            "x11 (xsel)"
        }
    }

    fn is_available(&self) -> bool {
        (self.xclip.is_some() || self.xsel.is_some())
            && std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
    }

    fn copy(&self, content: &str) -> Result<()> {
        if let Some(bin) = &self.xclip {
            return run_clipboard_pipe(bin, &["-selection", "clipboard", "-in"], content);
        }
        if let Some(bin) = &self.xsel {
            return run_clipboard_pipe(bin, &["--clipboard", "--input"], content);
        }
        Err(ChatyError::ClipboardUnavailable(
            "Neither xclip nor xsel is installed".into(),
        ))
    }
}

pub struct Osc52Clipboard {
    allow_osc52: bool,
    force_available: bool,
}

impl Osc52Clipboard {
    pub fn new(allow_osc52: bool) -> Self {
        Self {
            allow_osc52,
            force_available: false,
        }
    }

    pub fn encode_sequence(content: &str, in_tmux: bool) -> String {
        let encoded = STANDARD.encode(content.as_bytes());
        let seq = format!("\x1b]52;c;{encoded}\x07");
        if in_tmux {
            format!("\x1bPtmux;\x1b{seq}\x1b\\")
        } else {
            seq
        }
    }
}

impl ClipboardProvider for Osc52Clipboard {
    fn name(&self) -> &'static str {
        "osc52"
    }

    fn is_available(&self) -> bool {
        if !self.allow_osc52 {
            return false;
        }
        if self.force_available {
            return true;
        }
        let term = std::env::var("TERM").unwrap_or_default();
        !term.is_empty() && term != "dumb"
    }

    fn copy(&self, content: &str) -> Result<()> {
        if !self.allow_osc52 {
            return Err(ChatyError::ClipboardUnavailable("OSC52 is disabled".into()));
        }
        // Bound OSC52 payload to 1 MiB raw text to protect terminal emulators from huge escape bursts.
        if content.len() > 1_048_576 {
            return Err(ChatyError::ClipboardUnavailable(
                "Content exceeds 1 MiB OSC52 terminal clipboard limit".into(),
            ));
        }
        let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
        let seq = Self::encode_sequence(content, in_tmux);
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(seq.as_bytes())?;
        stdout.flush()?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardDiagnostics {
    pub wayland_display: bool,
    pub wl_copy_found: bool,
    pub x11_display: bool,
    pub xclip_found: bool,
    pub xsel_found: bool,
    pub osc52_supported: bool,
    pub active_provider: String,
}

pub struct ClipboardService {
    wayland: WaylandClipboard,
    x11: X11Clipboard,
    osc52: Osc52Clipboard,
    pref: ClipboardProviderPref,
}

impl ClipboardService {
    pub fn new(pref: ClipboardProviderPref, osc52_fallback: bool) -> Self {
        Self {
            wayland: WaylandClipboard::new(),
            x11: X11Clipboard::new(),
            osc52: Osc52Clipboard::new(osc52_fallback),
            pref,
        }
    }

    pub fn diagnostics(&self) -> ClipboardDiagnostics {
        ClipboardDiagnostics {
            wayland_display: std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()),
            wl_copy_found: self.wayland.bin.is_some(),
            x11_display: std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()),
            xclip_found: self.x11.xclip.is_some(),
            xsel_found: self.x11.xsel.is_some(),
            osc52_supported: self.osc52.is_available(),
            active_provider: self
                .select_providers()
                .first()
                .map(|p| p.name().to_string())
                .unwrap_or_else(|| "none (install wl-copy or xclip)".into()),
        }
    }

    fn select_providers(&self) -> Vec<&dyn ClipboardProvider> {
        let mut order: Vec<&dyn ClipboardProvider> = Vec::new();
        match self.pref {
            ClipboardProviderPref::Wayland => {
                if self.wayland.is_available() {
                    order.push(&self.wayland);
                }
            }
            ClipboardProviderPref::X11 => {
                if self.x11.is_available() {
                    order.push(&self.x11);
                }
            }
            ClipboardProviderPref::Osc52 => {
                if self.osc52.is_available() {
                    order.push(&self.osc52);
                }
            }
            ClipboardProviderPref::Auto => {
                if self.wayland.is_available() {
                    order.push(&self.wayland);
                }
                if self.x11.is_available() {
                    order.push(&self.x11);
                }
                if self.osc52.is_available() {
                    order.push(&self.osc52);
                }
            }
        }
        order
    }

    pub fn copy_text(&self, content: &str) -> Result<&'static str> {
        if content.is_empty() {
            return Err(ChatyError::ClipboardUnavailable(
                "Nothing selected to copy".into(),
            ));
        }

        let providers = self.select_providers();
        if providers.is_empty() {
            return Err(ChatyError::ClipboardUnavailable(
                "No clipboard provider available. Install wl-copy (Wayland) or xclip/xsel (X11), or enable OSC52 / terminal selection.".into(),
            ));
        }

        let mut last_err = None;
        for provider in providers {
            match provider.copy(content) {
                Ok(()) => return Ok(provider.name()),
                Err(e) => last_err = Some(e),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            ChatyError::ClipboardUnavailable("All clipboard providers failed".into())
        }))
    }
}

fn find_binary(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn run_clipboard_pipe(bin: &PathBuf, args: &[&str], content: &str) -> Result<()> {
    // Note: No shell interpolation; explicit executable + args + stdin pipe.
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            ChatyError::ClipboardUnavailable(format!("Failed spawning {}: {e}", bin.display()))
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(content.as_bytes()).map_err(|e| {
            ChatyError::ClipboardUnavailable(format!("Failed writing clipboard stdin: {e}"))
        })?;
    }

    // wl-copy / xclip may fork into background to hold selection; wait briefly without blocking UI.
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(ChatyError::ClipboardUnavailable(format!(
                    "{} exited with status {status}",
                    bin.display()
                )));
            }
            Ok(None) => {
                if start.elapsed() >= Duration::from_millis(350) {
                    // Tool forked/persisted to serve X11/Wayland clipboard selection.
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                return Err(ChatyError::ClipboardUnavailable(format!(
                    "Error checking clipboard process: {e}"
                )));
            }
        }
    }
}
