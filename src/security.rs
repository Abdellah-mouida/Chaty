use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use tracing_subscriber::EnvFilter;
use url::Url;

use crate::errors::{ChatyError, Result};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub themes_dir: PathBuf,
    pub config_file: PathBuf,
    pub mcp_file: PathBuf,
    pub plugins_file: PathBuf,
    pub db_file: PathBuf,
    pub log_file: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| ChatyError::Config("HOME environment variable is not set".into()))?;

        let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_data = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let xdg_cache = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"));

        let config_dir = xdg_config.join("chaty");
        let data_dir = xdg_data.join("chaty");
        let cache_dir = xdg_cache.join("chaty");
        let themes_dir = config_dir.join("themes");

        Ok(Self {
            config_file: config_dir.join("config.toml"),
            mcp_file: config_dir.join("mcp.toml"),
            plugins_file: config_dir.join("plugins.toml"),
            db_file: data_dir.join("chaty.db"),
            log_file: cache_dir.join("chaty.log"),
            config_dir,
            data_dir,
            cache_dir,
            themes_dir,
        })
    }

    pub fn from_base(base: &Path) -> Self {
        let config_dir = base.join("config");
        let data_dir = base.join("data");
        let cache_dir = base.join("cache");
        let themes_dir = config_dir.join("themes");
        Self {
            config_file: config_dir.join("config.toml"),
            mcp_file: config_dir.join("mcp.toml"),
            plugins_file: config_dir.join("plugins.toml"),
            db_file: data_dir.join("chaty.db"),
            log_file: cache_dir.join("chaty.log"),
            config_dir,
            data_dir,
            cache_dir,
            themes_dir,
        }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.themes_dir,
        ] {
            ensure_secure_dir(dir)?;
        }
        Ok(())
    }
}

pub fn ensure_secure_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
    }
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Err(ChatyError::Security(format!(
            "Refusing symlink directory: {}",
            dir.display()
        )));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Atomically writes sensitive file contents with 0600 permissions in the target directory.
pub fn write_atomic_secure(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| ChatyError::Security("Target path has no parent directory".into()))?;
    ensure_secure_dir(parent)?;

    if path.exists() {
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(ChatyError::Security(format!(
                "Refusing to write through symlink: {}",
                path.display()
            )));
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ChatyError::Security("Invalid target filename".into()))?;
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);

    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Validates a relative path from an untrusted archive or theme/plugin name.
pub fn validate_safe_relative_path(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(ChatyError::Security("Empty or NUL-containing path".into()));
    }
    let candidate = Path::new(raw);
    let mut clean = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ChatyError::Security(format!(
                    "Disallowed path component in '{raw}'"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ChatyError::Security("Path resolves to empty".into()));
    }
    Ok(clean)
}

/// Validates an external HTTPS endpoint or trusted browser authorization URL.
pub fn validate_https_url(raw: &str, allow_loopback_http: bool) -> Result<Url> {
    let url =
        Url::parse(raw).map_err(|e| ChatyError::Security(format!("Invalid URL '{raw}': {e}")))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if allow_loopback_http => {
            let host = url.host_str().unwrap_or("");
            if host == "127.0.0.1" || host == "localhost" || host == "::1" {
                Ok(url)
            } else {
                Err(ChatyError::Security(
                    "HTTP URLs are only allowed for localhost/127.0.0.1; use HTTPS".into(),
                ))
            }
        }
        other => Err(ChatyError::Security(format!(
            "Unsupported URL scheme '{other}'; HTTPS is required"
        ))),
    }
}

/// Redacts tokens, API keys, authorization codes, and secret URL query params from logs.
pub fn redact_secrets(input: &str) -> String {
    static RE_BEARER: OnceLock<Regex> = OnceLock::new();
    static RE_OPENAI_KEY: OnceLock<Regex> = OnceLock::new();
    static RE_AUTH_KV: OnceLock<Regex> = OnceLock::new();
    static RE_URL_SECRET: OnceLock<Regex> = OnceLock::new();

    let re_bearer =
        RE_BEARER.get_or_init(|| Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9\-._~+/]+=*").unwrap());
    let re_key = RE_OPENAI_KEY.get_or_init(|| Regex::new(r"\bsk-[A-Za-z0-9_\-]{12,}\b").unwrap());
    let re_kv = RE_AUTH_KV.get_or_init(|| {
        Regex::new(r#"(?i)("(?:access_?token|refresh_?token|id_?token|api_?key|authorization|secret|password|user_?code)"\s*:\s*")([^"]+)(")"#).unwrap()
    });
    let re_url = RE_URL_SECRET.get_or_init(|| {
        Regex::new(
            r"(?i)([?&](?:code|token|access_token|refresh_token|state|client_secret)=)[^&\s]+",
        )
        .unwrap()
    });

    let s = re_bearer.replace_all(input, "${1}[REDACTED]");
    let s = re_key.replace_all(&s, "sk-[REDACTED]");
    let s = re_kv.replace_all(&s, "${1}[REDACTED]${3}");
    re_url.replace_all(&s, "${1}[REDACTED]").into_owned()
}

pub fn init_logging(paths: &AppPaths, diagnostic: bool) {
    let _ = paths.ensure_dirs();
    let filter = if diagnostic {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("chaty=info"))
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("chaty=warn"))
    };
    if let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&paths.log_file)
    {
        let _ = fs::set_permissions(&paths.log_file, fs::Permissions::from_mode(0o600));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .try_init();
    }
}

pub fn open_url_in_browser(raw_url: &str) -> Result<()> {
    let url = validate_https_url(raw_url, true)?;
    let url_str = url.as_str();
    let candidates = [("xdg-open", vec![url_str]), ("gio", vec!["open", url_str])];
    for (bin, args) in candidates {
        if let Ok(child) = std::process::Command::new(bin)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            drop(child);
            return Ok(());
        }
    }
    Err(ChatyError::RuntimeUnavailable(
        "Could not launch browser (xdg-open / gio unavailable)".into(),
    ))
}
